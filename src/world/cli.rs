//! `gate world ...`: the CLI side. Each command returns an [`Out`]: the exit code (0 ok, 1
//! error, 2 refused or not applied), the `--json` object and the text for people.
//!
//! The CLI does the thinking (reads files, diffs, plans); serve queues a world job for the
//! copy's plugin and moves bytes; the plugin finds units, sets ids, applies ops and serializes.
//! Every command works in the worktree's copy: world edits reach the shared place only through
//! `gate land`, which lands owned units (W4a, `super::land`). The exceptions read the shared
//! place under the land lease: `gate world adopt <unit> --shared` ([`adopt_shared`]) and
//! `gate world pull <unit> --from shared` ([`pull_shared`], ids for hand-added parts only).

use super::diff::{changes, plan};
use super::files::{coord_retired, id_from_path, overlapping, split_path, valid_unit_id, OutRef, UnitDecl, World};
use super::ids::base_nodes;
use super::text::dump;
use super::tree::Tree;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What a command ends with.
pub struct Out {
    pub code: i32,
    pub v: Value,
    pub text: String,
}

impl Out {
    pub fn err(code: i32, msg: impl Into<String>) -> Out {
        let msg = msg.into();
        Out { code, v: json!({"error": msg, "exitCode": code}), text: msg }
    }
}

/// Where a command runs.
pub struct Ctx {
    pub port: u16,
    pub project: PathBuf,
    /// `--copy`; else the worktree's one copy.
    pub copy: Option<String>,
    pub cwd: PathBuf,
}

/// How long to wait for a busy copy, and for its plugin to finish a job.
const BUSY_WAIT: Duration = Duration::from_secs(120);
const JOB_WAIT: Duration = Duration::from_secs(180);
/// Units above these sizes freeze a Studio noticeably when serialized (design 3.2): the one
/// freeze budget, [`super::live::BUDGET`] (W-S6's numbers).
pub(crate) const WARN_INSTANCES: usize = super::live::BUDGET.instances;
pub(crate) const WARN_BYTES: usize = super::live::BUDGET.bytes;

/// The size warning's words for a unit of `instances` instances: above
/// [`super::live::STRONG_WARN_INSTANCES`] a single write freezes a Studio for over 100 ms.
pub(crate) fn freeze_words(instances: usize) -> &'static str {
    if instances > super::live::STRONG_WARN_INSTANCES {
        "each write of it freezes a Studio for over 100 ms"
    } else {
        "serializing it freezes a Studio"
    }
}

// ---------------------------------------------------------------------------------------------
// talking to serve

pub(crate) fn http(port: u16, method: &str, path: &str, body: &[u8]) -> Result<(u16, Vec<u8>), String> {
    crate::http1::request(port, method, path, body, crate::patience(Duration::from_secs(60)))
        .map_err(|e| format!("can't reach gate serve on 127.0.0.1:{port} ({e}). Start it (gate serve) in the project's repo, or pass --port"))
}

fn http_json(port: u16, method: &str, path: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
    let b = body.map(|b| b.to_string()).unwrap_or_default();
    let (code, out) = http(port, method, path, b.as_bytes())?;
    Ok((code, serde_json::from_slice(&out).unwrap_or(Value::Null)))
}

/// Why a world job gave no report.
pub(crate) struct JobError {
    pub error: String,
    /// The plugin may have run it (it was queued, or may have been): what it wrote is unknown.
    /// False: gate serve refused it, so nothing ran.
    pub may_have_run: bool,
}

impl From<JobError> for String {
    fn from(e: JobError) -> String {
        e.error
    }
}

/// Queues a world job and waits for the plugin to report it. Returns the job report.
pub(crate) fn run_job(port: u16, body: &Value) -> Result<Value, JobError> {
    let queued = queue_job(port, body)?;
    wait_job(port, body, queued).map_err(|error| JobError { error, may_have_run: true })
}

/// [`run_job`] for a job whose serve must say `mark: true` when it queues it (a field an older
/// serve would ignore); `older` is the refusal when it doesn't, and nothing was run then only if
/// the job was refused, so callers send such a job first and harmlessly (a read).
pub(crate) fn run_job_marked(port: u16, body: &Value, mark: &str, older: &str) -> Result<Value, JobError> {
    let queued = queue_job(port, body)?;
    if queued[mark] != true {
        let _ = wait_job(port, body, queued);
        return Err(JobError { error: older.to_string(), may_have_run: true });
    }
    wait_job(port, body, queued).map_err(|error| JobError { error, may_have_run: true })
}

/// This run's token on its copy jobs (`hold`): serve keeps the copy in this command from one of
/// its jobs to the next, so `gate test --copy` can't start in between (see [`release_holds`]).
fn hold_token() -> &'static str {
    static TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TOKEN.get_or_init(|| {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        format!("{}-{nanos}", std::process::id())
    })
}

/// The copies (with their serve's port) this run's jobs went into, to release at its end.
static HELD: std::sync::Mutex<Vec<(u16, String)>> = std::sync::Mutex::new(Vec::new());

/// `body` with this run's `hold` when it is a copy's job (the real place is never held).
pub(crate) fn with_hold(body: &Value) -> Value {
    let mut b = body.clone();
    if b.get("place").is_none() && b.get("copy").and_then(Value::as_str).is_some() {
        b["hold"] = json!(hold_token());
        b["requester"] = json!(crate::requester::Requester::from_env(std::env::current_dir().ok().as_deref()));
    }
    b
}

/// Set when serve refused a world job because the copy plays (`playing`): the command exits 2
/// (refused, nothing applied).
static PLAY_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a world job of this run was refused because its copy plays.
pub fn play_refused() -> bool {
    PLAY_REFUSED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Ends this run's hold on every copy its jobs went into, so `gate test --copy` may start
/// there. Call once, as a `gate world` command ends; errors (no serve, a serve older than the
/// route) change nothing: the mark then lapses by itself.
pub fn release_holds() {
    let held = std::mem::take(&mut *HELD.lock().unwrap_or_else(|e| e.into_inner()));
    for (port, copy) in held {
        let _ = crate::http1::request(port, "POST", "/gate/world/release", json!({"copy": copy, "hold": hold_token()}).to_string().as_bytes(), crate::patience(Duration::from_secs(10)));
    }
}

/// Queues a world job (waiting while the place is busy). Returns serve's answer.
fn queue_job(port: u16, body: &Value) -> Result<Value, JobError> {
    let refused = |error: String| JobError { error, may_have_run: false };
    let mut busy = crate::BusyWait::new();
    let mut backoff = Duration::from_millis(250);
    let body = &with_hold(body);
    loop {
        let (code, v) = http_json(port, "POST", "/gate/world", Some(body)).map_err(|error| JobError { error, may_have_run: true })?;
        if code == 200 {
            if let (Some(copy), true) = (body["copy"].as_str(), body.get("hold").is_some()) {
                let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
                if !held.iter().any(|(p, c)| *p == port && c == copy) {
                    held.push((port, copy.to_string()));
                }
            }
            return Ok(v);
        }
        let msg = v["error"].as_str().unwrap_or("the world job was refused").to_string();
        if code == 404 && msg.contains("no route") {
            return Err(refused(format!("the gate serve on 127.0.0.1:{port} is older than this gate and has no world jobs: stop it and start gate serve again with this gate")));
        }
        if code == 400 && msg.contains("unknown world job kind") && body["kind"] == "assets" {
            return Err(refused(format!("the gate serve on 127.0.0.1:{port} is older than this gate and can't run gate world assets: stop it and start gate serve again with this gate (then gate plugin install, and restart the copy's Studio)")));
        }
        if code == 400 && msg.contains("works in copies only") && body.get("place").is_some() {
            return Err(refused(format!("the gate serve on 127.0.0.1:{port} is older than this gate and can't land world units: stop it and start gate serve again with this gate")));
        }
        if code == 400 && msg.contains("nothing pulls from the shared place") {
            return Err(refused(format!("the gate serve on 127.0.0.1:{port} is older than this gate and can't pull from the shared place: stop it and start gate serve again with this gate (then gate plugin install, and restart Studio)")));
        }
        if code == 400 && msg.contains("terrain jobs run only in copies") && body.get("place").is_some() {
            return Err(refused(format!(
                "the gate serve on 127.0.0.1:{port} is older than this gate and {}: stop it and start gate serve again with this gate (then gate plugin install, and restart Studio)",
                super::NO_TERRAIN_LAND
            )));
        }
        if code == 409 && v["retry"] == true && busy.again(&v, BUSY_WAIT) {
            if backoff == Duration::from_millis(250) {
                eprintln!("waiting: {msg}");
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_secs(4));
            continue;
        }
        // only a refusal that stands: a play that ended while it asked again doesn't exit 2
        if v["playing"] == true {
            PLAY_REFUSED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        return Err(refused(msg));
    }
}

/// Waits for the plugin's report of a queued world job (`report`: serve's answer so far).
pub(crate) fn wait_job(port: u16, body: &Value, mut report: Value) -> Result<Value, String> {
    let id = report["job"].as_u64().unwrap_or(0);
    let waiting = Instant::now();
    while report["state"] == "queued" || report["state"] == "sent" {
        if waiting.elapsed() > crate::patience(JOB_WAIT) {
            return Err(if body.get("place").is_some() {
                "the shared Studio hasn't finished the world job. Check `gate status` (is the place connected and Gate on?)".to_string()
            } else {
                "the copy's Studio hasn't finished the world job. Check `gate copy list` (is the copy up, or stuck?)".to_string()
            });
        }
        std::thread::sleep(Duration::from_millis(150));
        let (code, r) = http_json(port, "GET", &format!("/gate/push?id={id}"), None)?;
        if code != 200 {
            return Err(r["error"].as_str().unwrap_or("the world job was lost; run the command again").to_string());
        }
        report = r;
    }
    if report["state"] == "failed" {
        return Err(report["error"].as_str().unwrap_or("the world job failed").to_string());
    }
    Ok(report)
}

/// The serialization the plugin uploaded for `unit` in job `job`.
pub(crate) fn fetch_blob(port: u16, job: u64, unit: &str) -> Result<Vec<u8>, String> {
    let (code, bytes) = http(port, "GET", &format!("/gate/world/blob?job={job}&unit={unit}"), b"")?;
    if code != 200 {
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        return Err(v["error"].as_str().unwrap_or("the unit's bytes didn't arrive").to_string());
    }
    Ok(bytes)
}

pub(crate) fn results(report: &Value) -> Vec<Value> {
    report["results"].as_array().cloned().unwrap_or_default()
}

pub(crate) fn result_for<'a>(rs: &'a [Value], unit: &str) -> Option<&'a Value> {
    rs.iter().find(|r| r["unit"] == unit)
}

// ---------------------------------------------------------------------------------------------
// the copy and the units

/// The copy world commands go into: `--copy`, else the one copy registered for this worktree.
pub fn copy_for(ctx: &Ctx) -> Result<String, String> {
    if let Some(c) = &ctx.copy {
        return Ok(c.clone());
    }
    let none = "this worktree has no copy. World commands work in your copy: `gate copy new --id <card>` and `gate studio up <card>` first (or pass --copy <id>). The shared place takes world edits through gate land; live edits there are only for places without a world folder and for hot-fixes the person says yes to, under Coord claims unless the place retired Coord (`gate world coord`)";
    let (Some(top), _) = crate::copies::worktree_of(&ctx.cwd) else { return Err(none.into()) };
    let reg = crate::copies::Copies::open()?.load()?;
    let norm = |p: &Path| crate::server::canonical(p).unwrap_or(p.to_path_buf()).to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let mine: Vec<String> = reg.copies.iter().filter(|c| c.worktree.as_deref().is_some_and(|w| norm(w) == norm(&top))).map(|c| c.id.clone()).collect();
    match mine.as_slice() {
        [] => Err(none.into()),
        [one] => Ok(one.clone()),
        many => Err(format!("this worktree has several copies ({}); pass --copy <id>", many.join(", "))),
    }
}

fn world_of(ctx: &Ctx) -> Result<(World, Vec<UnitDecl>), String> {
    let w = World::find(&ctx.project)?;
    let units = w.load_units()?;
    Ok((w, units))
}

/// Whether the project's world declares a unit called `id`.
pub fn declares(project: &Path, id: &str) -> bool {
    World::find(project).and_then(|w| w.load_units()).is_ok_and(|l| l.iter().any(|d| d.id == id))
}

/// What a command works on: declared units and terrain boxes. `ids` are unit ids, `terrain`
/// (every declared box) or `terrain:<range>`; none is everything declared.
struct Picked {
    units: Vec<UnitDecl>,
    boxes: Vec<super::terrain::BoxId>,
    terrain: super::terrain::Files,
    warnings: Vec<String>,
}

fn pick_both(world: &World, decls: &[UnitDecl], ids: &[String]) -> Result<Picked, String> {
    let terrain = super::terrain::Files::of(&world.dir);
    // the word `terrain` is a unit when one is called that (an older gate could declare it)
    let unit_named = decls.iter().any(|d| d.id == super::terrain::PREFIX);
    let select = |id: &String| if unit_named && id == super::terrain::PREFIX { None } else { super::terrain::selector(id) };
    // read only when the command is about terrain: a bad terrain.json doesn't stop a unit
    let declared = if ids.is_empty() || ids.iter().any(|id| select(id).is_some()) { terrain.load_decl()?.boxes() } else { vec![] };
    let mut warnings = vec![];
    if ids.iter().any(|id| id == super::terrain::PREFIX) && unit_named && terrain.decl_file().is_file() {
        warnings.push("`terrain` is the unit of that name here: name terrain boxes as terrain:<range> (the ranges are in world/terrain/terrain.json), or name nothing for everything".to_string());
    }
    if ids.is_empty() {
        if decls.is_empty() && declared.is_empty() {
            return Err("the world declares no units or terrain yet: `gate world add <path>` (e.g. Workspace.Map.Harbor) or `gate world add terrain:<x0_y0_z0>..<x1_y1_z1>` first".into());
        }
        return Ok(Picked { units: decls.to_vec(), boxes: declared, terrain, warnings });
    }
    let mut unit_ids = vec![];
    let mut boxes = vec![];
    for id in ids {
        match select(id) {
            None => unit_ids.push(id.clone()),
            Some(sel) => match sel? {
                None if declared.is_empty() => return Err("the world declares no terrain yet: gate world add terrain:<x0_y0_z0>..<x1_y1_z1> first".into()),
                None => boxes.extend(declared.iter().copied()),
                Some(r) => {
                    for b in r.boxes() {
                        if !declared.contains(&b) {
                            return Err(format!("terrain box {} isn't declared (world/terrain/terrain.json): gate world add terrain:{} first", b.name(), b.name()));
                        }
                        boxes.push(b);
                    }
                }
            },
        }
    }
    boxes.sort();
    boxes.dedup();
    let units = if unit_ids.is_empty() { vec![] } else { pick(decls, &unit_ids)? };
    Ok(Picked { units, boxes, terrain, warnings })
}

/// The exit code of two halves (units, terrain): an error wins, then a refusal.
fn combine(a: i32, b: i32) -> i32 {
    if a == 1 || b == 1 {
        1
    } else {
        a.max(b)
    }
}

/// A terrain half that failed after the units half ran: its error goes beside the units' report
/// (which says what was already written) instead of replacing it. With no units picked the
/// command's only answer is the error.
fn terrain_half(units: bool, r: Result<(Value, Vec<String>), String>) -> Result<(Value, Vec<String>), String> {
    match r {
        Err(e) if units => Ok((json!({"error": e, "boxes": [], "slots": {}}), vec![])),
        r => r,
    }
}

/// The declared units named (all when none are).
pub(super) fn pick(units: &[UnitDecl], ids: &[String]) -> Result<Vec<UnitDecl>, String> {
    if ids.is_empty() {
        if units.is_empty() {
            return Err("the world declares no units yet: `gate world add <path>` (e.g. Workspace.Map.Harbor) first".into());
        }
        return Ok(units.to_vec());
    }
    ids.iter()
        .map(|id| units.iter().find(|u| &u.id == id).cloned().ok_or_else(|| format!("{id} isn't a declared unit (world/units.json); declare it with gate world add <path> --id {id}")))
        .collect()
}

fn read_tree(path: &Path) -> Result<Option<(Vec<u8>, Tree)>, String> {
    match std::fs::read(path) {
        Ok(b) => {
            let t = Tree::read(&b).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(Some((b, t)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

pub(super) fn texts(list: &[Value]) -> Vec<String> {
    list.iter().filter_map(|c| c["text"].as_str().map(String::from)).collect()
}

// ---------------------------------------------------------------------------------------------
// scripts inside units (design world.md section 9, roadmap D4 (a))

/// The classes a project delivers as code.
pub(crate) const SCRIPT_CLASSES: [&str; 3] = ["Script", "LocalScript", "ModuleScript"];

/// How every refusal of a script the project delivers starts (serve's ids answer and the CLI's
/// own check), so the CLI tells those from refused `GateId`s.
pub(crate) const CODE_WHY: &str = "code belongs to the project";

/// The `why` of a refused script at `path` that the project delivers from `file`.
pub(crate) fn code_why(file: &str, path: &str) -> String {
    format!("{CODE_WHY}: {file} delivers {path} as code, so the unit can't hold it too")
}

/// The project file that delivers `d`, relative to the project's root.
pub(crate) fn source_name(code: &crate::project::Desired, d: &crate::project::DInst) -> String {
    match &d.file {
        Some(f) => f.strip_prefix(&code.root).unwrap_or(f).to_string_lossy().replace('\\', "/"),
        None => "the project file".to_string(),
    }
}

/// The scripts the project delivers, `{dotted path: source file}`: a pull job carries them, so
/// serve refuses such a script while it gives ids, before the plugin stamps the copy (a stamp
/// after a refused pull would bless the copy's edits, and the next push would drop them).
pub(crate) fn code_paths(code: &crate::project::Desired) -> serde_json::Map<String, Value> {
    code.insts.iter().filter(|(_, d)| SCRIPT_CLASSES.contains(&d.class.as_str())).map(|(k, d)| (k.join("."), json!(source_name(code, d)))).collect()
}

/// A script found inside a unit: its full instance path from the service down, its class, and
/// the project file that also delivers it as code (`None`: the project doesn't).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UnitScript {
    pub path: Vec<String>,
    pub class: String,
    pub from: Option<String>,
}

/// Every script in `tree` (the unit whose root sits at `unit_path`), outside derived subtrees
/// (Studio regenerates those), each with the project file that delivers code at its path in
/// `code`. A script the project delivers is refused at pull and add (code belongs to the
/// project); the others are warned about (they would land as world, without code provenance).
pub(crate) fn unit_scripts(tree: &Tree, unit_path: &[String], code: &crate::project::Desired) -> Vec<UnitScript> {
    let prefix = &unit_path[..unit_path.len().saturating_sub(1)];
    let mut out = vec![];
    for (i, n) in tree.nodes.iter().enumerate() {
        if n.derived || !SCRIPT_CLASSES.contains(&n.class.as_str()) {
            continue;
        }
        let mut names = vec![];
        let mut at = Some(i);
        while let Some(k) = at {
            names.push(tree.nodes[k].name.clone());
            at = tree.nodes[k].parent;
        }
        names.reverse();
        let path: Vec<String> = prefix.iter().cloned().chain(names).collect();
        let from = code.insts.get(&path).filter(|d| SCRIPT_CLASSES.contains(&d.class.as_str())).map(|d| source_name(code, d));
        out.push(UnitScript { path, class: n.class.clone(), from });
    }
    out
}

/// The refusal entries (`refused` in the unit's JSON) for the scripts the project delivers.
pub(crate) fn mapped_script_refusals(scripts: &[UnitScript]) -> Vec<Value> {
    scripts
        .iter()
        .filter_map(|s| {
            let from = s.from.as_deref()?;
            let path = s.path.join(".");
            Some(json!({"path": path, "class": s.class, "file": from, "why": code_why(from, &path)}))
        })
        .collect()
}

/// A unit's error when the project delivers `n` of its scripts. Deleting them from the copy
/// doesn't last (`gate push` delivers them there again), so the remedy is to part the mapping
/// and the unit.
pub(crate) fn script_refusal_error(id: &str, n: usize) -> String {
    format!(
        "{n} script(s) in unit {id} are code the project also delivers at the same path; nothing of the unit was written. Code belongs to the project, and gate push puts it back at that path, so deleting it from the copy doesn't last: move the project's mapping out of the unit's path (or the unit away from it), then pull again"
    )
}

/// The warning for scripts in unit `id` that the project doesn't deliver (`None`: there are none).
pub(crate) fn unmapped_scripts_warning(id: &str, scripts: &[UnitScript]) -> Option<String> {
    let list: Vec<String> = scripts.iter().filter(|s| s.from.is_none()).map(|s| format!("{} [{}]", s.path.join("."), s.class)).collect();
    if list.is_empty() {
        return None;
    }
    let shown = list.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    let more = if list.len() > 5 { format!(" and {} more", list.len() - 5) } else { String::new() };
    Some(format!(
        "{id}: {} script(s) in the unit that the project doesn't deliver: {shown}{more}. They land as world, without code provenance (no GateLand stamp, so no guard against another repo's land replacing them); to land them as code, move them into the project's source and out of the unit",
        list.len()
    ))
}

// ---------------------------------------------------------------------------------------------
// pull

/// Pulls `picked` from the copy into the worktree (with `adopt`, a unit not yet marked in the
/// copy is found by its path and marked). Returns per unit a JSON summary, and warnings.
///
/// A unit holding a script the project also delivers as code is refused (nothing of it is
/// written); scripts the project doesn't deliver are warned about ([`unit_scripts`]).
fn pull_units(port: u16, copy: &str, world: &World, decls: &mut [UnitDecl], picked: &[UnitDecl], adopt: bool) -> Result<(Vec<Value>, Vec<String>), String> {
    pull_copy(port, copy, world, decls, picked, adopt, true)
}

/// [`pull_units`] (scripts checked too) that writes a copy whose only difference from the file
/// is child order: for `gate world merge`, whose order ops put theirs' order there on purpose.
pub(super) fn pull_units_with_order(port: u16, copy: &str, world: &World, decls: &mut [UnitDecl], picked: &[UnitDecl]) -> Result<(Vec<Value>, Vec<String>), String> {
    pull_copy(port, copy, world, decls, picked, false, false)
}

/// [`pull_from`] a copy, with the project's scripts to check the units against.
fn pull_copy(port: u16, copy: &str, world: &World, decls: &mut [UnitDecl], picked: &[UnitDecl], adopt: bool, keep_order: bool) -> Result<(Vec<Value>, Vec<String>), String> {
    let (code, mut warnings) = match crate::project::load(&world.project) {
        Ok(d) => (Some(d), vec![]),
        Err(e) => (None, vec![format!("the project didn't read ({e}), so scripts in units weren't checked against the code it delivers; fix it and pull again")]),
    };
    let (out, w) = pull_from(port, &json!({"copy": copy, "kind": "pull"}), &format!("copy {copy}"), world, decls, picked, adopt, keep_order, code.as_ref())?;
    warnings.extend(w);
    Ok((out, warnings))
}

/// [`pull_units`] from `target` (`{copy, kind}`, or `{place, shared: true, kind: "adopt"}`),
/// named `label` in messages. `keep_order`: a copy that only holds children in another order
/// keeps the file as it is (see `order_only`). `code`: the project, to check scripts in units
/// against.
#[allow(clippy::too_many_arguments)]
fn pull_from(port: u16, target: &Value, label: &str, world: &World, decls: &mut [UnitDecl], picked: &[UnitDecl], adopt: bool, keep_order: bool, code: Option<&crate::project::Desired>) -> Result<(Vec<Value>, Vec<String>), String> {
    let mut bases = serde_json::Map::new();
    for u in picked {
        if let Some((_, t)) = read_tree(&world.unit_file(&u.id))? {
            bases.insert(u.id.clone(), json!(base_nodes(&t)));
        }
    }
    let mut spec: Vec<Value> = vec![];
    for u in picked {
        // the recorded references and joints: one whose other end this place lacks is kept (plugin)
        let mut one = json!({"id": u.id, "path": u.path, "adopt": adopt, "oldRefs": world.load_refs(&u.id)?, "oldJoints": world.load_joints(&u.id)?});
        if target["copy"].is_string() {
            // a plugin with `stampAfter` stamps the copy only once the files below are written
            one["stampAfter"] = json!(true);
        }
        spec.push(one);
    }
    let mut body = target.clone();
    body["units"] = json!(spec);
    body["bases"] = json!(bases);
    if let Some(code) = code {
        body["code"] = Value::Object(code_paths(code));
    }
    let report = run_job(port, &body)?;
    let job = report["job"].as_u64().unwrap_or(0);
    let rs = results(&report);
    let mut out = vec![];
    let mut warnings = vec![];
    // nothing is written until every unit has read: a failed pull leaves the worktree as it was
    let mut writes: Vec<PullWrite> = vec![];
    let mut reordered: Vec<(String, Vec<String>)> = vec![];
    for u in picked {
        let file = world.unit_file(&u.id);
        let Some(r) = result_for(&rs, &u.id) else {
            out.push(json!({"id": u.id, "state": "failed", "error": "the plugin didn't report this unit"}));
            continue;
        };
        // copy-made meshes and images (Object/Opaque content) serialize as nothing another
        // Studio loads: refused before anything is written. From a copy the plugin kept the
        // copy's stamp; in the shared place it wrote no id or mark (it says so in `error` too,
        // for a gate that doesn't know the list, so this is looked at first)
        let made = unuploaded_of(r);
        if !made.is_empty() {
            let words = unuploaded_words(&u.id, &made, target["shared"] == true, adopt);
            out.push(json!({"id": u.id, "state": "refused", "unuploaded": made, "error": words}));
            continue;
        }
        if let Some(e) = r["error"].as_str() {
            out.push(json!({"id": u.id, "state": "failed", "error": e}));
            continue;
        }
        if target["kind"] == "adopt" && r["found"] == true && !r["features"].as_array().is_some_and(|f| f.iter().any(|x| x == UNUPLOADED_FEATURE)) {
            warnings.push(format!(
                "{}: the Gate plugin in {label}'s Studio is older than this gate and can't tell whether the unit holds meshes or images made in that Studio and never uploaded (they would be empty in the file): run gate plugin install on that PC, restart its Studio, and look at the unit's MeshParts and images",
                u.id
            ));
        }
        if r["found"] != true {
            let why = r["why"].as_str().map(String::from).unwrap_or_else(|| format!("{label} has no unit {} (no instance with GateUnit = {:?}) and nothing at {}", u.id, u.id, u.path));
            out.push(json!({"id": u.id, "state": "missing", "error": why}));
            continue;
        }
        // refused while ids were given (so the plugin left the copy's stamp as it was): ids
        // another instance holds too, or scripts the project delivers (serve's check, below)
        let plugin_refused = r["refused"].as_array().cloned().unwrap_or_default();
        let (code_refused, id_refused): (Vec<Value>, Vec<Value>) = plugin_refused.iter().cloned().partition(|e| e["why"].as_str().is_some_and(|w| w.starts_with(CODE_WHY)));
        if !id_refused.is_empty() {
            out.push(json!({"id": u.id, "state": "refused", "refused": plugin_refused, "error": format!("{} instance(s) hold an id another instance holds too; nothing was written", id_refused.len())}));
            continue;
        }
        let bytes = match fetch_blob(port, job, &u.id).and_then(|b| Tree::read(&b).map(|t| (b, t)).map_err(|e| format!("{label}'s serialization of {} didn't read: {e}", u.id))) {
            Ok(x) => x,
            Err(e) => {
                out.push(json!({"id": u.id, "state": "failed", "error": e}));
                continue;
            }
        };
        let (bytes, tree) = bytes;
        if !tree.without_gid().is_empty() || !tree.duplicate_gids().is_empty() {
            out.push(json!({"id": u.id, "state": "failed", "error": format!(
                "the serialization of {} has {} instance(s) without a GateId and {} duplicate id(s) after the pull (an instance changed during it?); pull again",
                u.id, tree.without_gid().len(), tree.duplicate_gids().len())}));
            continue;
        }
        // scripts inside the unit (design 9, D4 (a)): code the project delivers belongs to it.
        // The entries come from the serialization (class, file); serve's refusal stands even
        // if this check finds nothing (the plugin didn't stamp, so nothing may be written).
        let scripts = code.map(|code| {
            let at = r["path"].as_str().and_then(|p| split_path(p).ok()).unwrap_or_else(|| split_path(&u.path).unwrap_or_default());
            unit_scripts(&tree, &at, code)
        });
        let mut refused = scripts.as_deref().map(mapped_script_refusals).unwrap_or_default();
        let stamped = !refused.is_empty() && code_refused.is_empty();
        if refused.is_empty() {
            refused = code_refused;
        }
        if !refused.is_empty() {
            let mut error = script_refusal_error(&u.id, refused.len());
            if stamped {
                // serve didn't refuse them (an older serve still running): the plugin stamped
                error.push_str(". The copy was stamped anyway (the running gate serve is older and didn't check scripts): restart gate serve, and don't `gate world push` this unit before it pulls, or the push drops the copy's edits to it");
            }
            out.push(json!({"id": u.id, "state": "refused", "refused": refused, "error": error}));
            continue;
        }
        if let Some(scripts) = &scripts {
            warnings.extend(unmapped_scripts_warning(&u.id, scripts));
        }
        let old = read_tree(&file)?;
        let changed: Vec<Value> = match &old {
            Some((_, t)) => changes(&t.pruned(), &tree.pruned()),
            None => vec![json!({"kind": "added", "text": format!("{} [{}]: new unit, {} instances", tree.path(0), tree.nodes[0].class, tree.nodes.len())})],
        };
        // the same bytes, or the same unit outside what Studio makes itself (derived subtrees,
        // references into them, a model's mesh caches): the file stays as it is, so a pull of an untouched unit is quiet
        let same = old.as_ref().is_some_and(|(b, t)| *b == bytes || t.same_content(&tree));
        // a copy that only holds some children in another order than the file (a land's replace
        // or insert put them last in the place the copy came from): the file keeps its order,
        // which gate world push puts back. Only from a copy: an adopt writes what the place holds.
        let parents = match &old {
            Some((_, t)) if keep_order && !same && target["kind"] == "pull" => order_only(t, &tree),
            _ => None,
        };
        let same = same || parents.is_some();
        reordered.extend(parents.map(|p| (u.id.clone(), p)));
        // references to outside the unit came out nil in the bytes: the plugin listed them
        let refs: Vec<OutRef> = match r.get("refs") {
            Some(list) => serde_json::from_value(list.clone()).map_err(|e| format!("the plugin's references for {} didn't read ({e}); run gate plugin install", u.id))?,
            None => world.load_refs(&u.id)?,
        };
        let was = world.load_refs(&u.id)?;
        let dropped: Vec<&OutRef> = was.iter().filter(|w| !refs.iter().any(|n| n.instance == w.instance && n.property == w.property)).collect();
        for d in &dropped {
            warnings.push(format!(
                "{}: {label}'s {} {} is empty, so the pull drops its recorded reference to {} (units/{}.refs.json). If it shouldn't have been cleared there, set it again in {label} and pull, or keep main's refs file",
                u.id, d.instance, d.property, d.target, u.id
            ));
        }
        // joints to outside the unit: serialization drops them whole, so the sidecar keeps them
        let joints: Vec<super::files::Joint> = match r.get("joints") {
            Some(list) => serde_json::from_value(list.clone()).map_err(|e| format!("the plugin's joints for {} didn't read ({e}); run gate plugin install", u.id))?,
            None => world.load_joints(&u.id)?,
        };
        // from the shared place the sidecars count too: one that changed is a pulled unit, the
        // bytes the same or not (a copy's pull goes by the file alone, as docs/agents.md says)
        let side = if target["shared"] == true && target["kind"] == "pull" { sidecar_changes((&was, &world.load_joints(&u.id)?), (&refs, &joints)) } else { vec![] };
        writes.push(PullWrite { id: u.id.clone(), bytes: (!same).then(|| bytes.clone()), refs: refs.clone(), joints: joints.clone() });
        for j in &joints {
            warnings.push(format!("{}: {} {} joins {} and {} across the unit's edge: it travels in units/{}.joints.json, not in the rbxm", u.id, j.class, j.name, j.part0, j.part1, u.id));
        }
        if tree.nodes.len() > WARN_INSTANCES || bytes.len() > WARN_BYTES {
            warnings.push(format!("unit {} is {} instances, {} bytes: {} for the land; split it into smaller units", u.id, tree.nodes.len(), bytes.len(), freeze_words(tree.nodes.len())));
        }
        for w in r["warnings"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            warnings.push(format!("{}: {w}", u.id));
        }
        // the path and class as the copy has them now (a renamed root moves its path)
        if let Some(d) = decls.iter_mut().find(|d| d.id == u.id) {
            // (not a path units.json can hold: a name with a dot, an empty name; keep the old one)
            if let Some(p) = r["path"].as_str().filter(|p| split_path(p).is_ok()) {
                d.path = p.to_string();
            }
            d.class = tree.nodes[0].class.clone();
        }
        out.push(json!({
            "id": u.id, "state": if same && side.is_empty() { "unchanged" } else { "pulled" }, "file": file, "bytes": bytes.len(), "hash": tree.hash,
            "instances": tree.nodes.len(), "idsSet": r["idsSet"], "changes": texts(&changed).into_iter().chain(side).collect::<Vec<_>>(), "refs": refs, "joints": joints, "derived": tree.derived_count(),
        }));
    }
    warnings.extend(order_warning(&reordered));
    if out.iter().any(|u| u["state"] == "failed") {
        for u in out.iter_mut().filter(|u| matches!(u["state"].as_str(), Some("pulled" | "unchanged"))) {
            u["state"] = json!("notWritten");
            u["error"] = json!("read fine, but another unit failed, so the pull wrote nothing; fix that and pull again");
        }
        return Ok((out, warnings));
    }
    // a pull from the shared place waited for the lease and the read: what was edited in the world
    // folder meanwhile is kept, and nothing written over it
    if target["shared"] == true && target["kind"] == "pull" && !writes.is_empty() {
        if let Some(d) = world_dirty(world)? {
            for u in out.iter_mut().filter(|u| matches!(u["state"].as_str(), Some("pulled" | "unchanged"))) {
                u["state"] = json!("refused");
                u["error"] = json!(dirty_words(world, &d));
            }
            return Ok((out, warnings));
        }
    }
    for w in &writes {
        if let Some(b) = &w.bytes {
            world.write_unit(&w.id, b)?;
        }
        world.save_refs(&w.id, &w.refs)?;
        world.save_joints(&w.id, &w.joints)?;
    }
    if let Some(copy) = target["copy"].as_str() {
        warnings.extend(stamp_written(port, copy, picked, &out, &rs));
    }
    Ok((out, warnings))
}

/// After a pull from `copy` wrote its files: the units whose plugin left the stamp to the CLI
/// (`stampAfter` in their result) are stamped with the fingerprint the pull read, where the copy
/// still holds it (one stamp-only apply). Returns warnings: a unit that couldn't be stamped still
/// reads as edited in the copy until it is pulled again.
fn stamp_written(port: u16, copy: &str, picked: &[UnitDecl], out: &[Value], rs: &[Value]) -> Vec<String> {
    let units: Vec<Value> = picked
        .iter()
        .filter(|u| out.iter().any(|o| o["id"] == u.id.as_str() && matches!(o["state"].as_str(), Some("pulled" | "unchanged"))))
        .filter_map(|u| {
            let r = result_for(rs, &u.id).filter(|r| r["stampAfter"] == true)?;
            Some(json!({"id": u.id, "path": u.path, "stamp": r["fp"].as_str()?}))
        })
        .collect();
    if units.is_empty() {
        return vec![];
    }
    let report = match run_job(port, &json!({"copy": copy, "kind": "apply", "units": units})) {
        Ok(r) => r,
        Err(e) => return vec![format!("the units were pulled, but marking them in copy {copy} failed ({}): gate world status may say editedInCopy; pull them again", String::from(e))],
    };
    let got = results(&report);
    let not: Vec<&str> = units.iter().filter_map(|u| u["id"].as_str()).filter(|id| result_for(&got, id).is_none_or(|r| r["stamped"] != true)).collect();
    if not.is_empty() {
        return vec![];
    }
    vec![format!("unit(s) {} changed in copy {copy} during the pull (or couldn't be marked): pull them again", not.join(", "))]
}

/// What a plugin whose adopts, pulls and live reads list content that isn't uploaded says in a
/// shared result's `features`.
const UNUPLOADED_FEATURE: &str = "unuploaded";

/// The content a world job's result `r` says was made in that Studio and never uploaded
/// (`unuploaded`: `[{path, gid?, class, property, kind}]`): it is empty in the serialization. None
/// listed also means an older plugin, which doesn't look.
pub(crate) fn unuploaded_of(r: &Value) -> Vec<Value> {
    r["unuploaded"].as_array().cloned().unwrap_or_default()
}

/// [`unuploaded_of`] in words: `Object MeshContent at Hut.Roof, ...`.
pub(crate) fn unuploaded_list(list: &[Value]) -> String {
    let mut what: Vec<String> = list.iter().take(10).map(|x| format!("{} {} at {}", x["kind"].as_str().unwrap_or("?"), x["property"].as_str().unwrap_or("?"), x["path"].as_str().unwrap_or("?"))).collect();
    if list.len() > 10 {
        what.push(format!("and {} more", list.len() - 10));
    }
    what.join(", ")
}

/// A pull's refusal of a unit holding content made in that Studio and never uploaded (the
/// plugin's `unuploaded` list). `shared`: a pull `--from shared` or an adopt (`adopt`), where
/// gate uploads nothing. In a copy `adopt` is `gate world add`, which declares the unit all the
/// same.
fn unuploaded_words(id: &str, list: &[Value], shared: bool, adopt: bool) -> String {
    let what = unuploaded_list(list);
    if shared {
        let (verb, nothing) = if adopt { ("an adopt", "nothing was committed or stamped") } else { ("a pull", "nothing was written to your files") };
        return format!(
            "unit {id} holds meshes or images made in the shared place's Studio that aren't uploaded ({what}): {verb} would write them empty, and gate world assets uploads only in a copy. Ask who made them to upload them as assets there; {nothing}"
        );
    }
    if adopt {
        return format!(
            "unit {id} is declared, but nothing was pulled: it holds meshes or images made in the copy that aren't uploaded ({what}), and a pull would write them empty. Run gate world assets {id} next: it uploads them, swaps in the asset ids and pulls (--dry-run first lists what it would upload, and as whom)"
        );
    }
    format!(
        "unit {id} holds meshes or images made in the copy that aren't uploaded ({what}): a pull would write them empty. Run gate world assets {id} first (it uploads them, swaps in the asset ids and pulls); nothing was written"
    )
}

/// What changed between two sets of sidecars (references, joints), in words.
pub(super) fn sidecar_changes(old: (&[OutRef], &[super::files::Joint]), new: (&[OutRef], &[super::files::Joint])) -> Vec<String> {
    let mut out = vec![];
    let to = |list: &[OutRef], r: &OutRef| list.iter().find(|x| x.instance == r.instance && x.property == r.property).map(|x| x.target.clone());
    let keys: std::collections::BTreeSet<&OutRef> = old.0.iter().chain(new.0).collect();
    for r in keys {
        let (was, now) = (to(old.0, r), to(new.0, r));
        let line = format!("ref {}.{}: {} -> {}", r.instance, r.property, was.as_deref().unwrap_or("(none)"), now.as_deref().unwrap_or("(none)"));
        if was != now && !out.contains(&line) {
            out.push(line);
        }
    }
    for (list, other, what) in [(old.1, new.1, "gone or changed"), (new.1, old.1, "new or changed")] {
        for j in list.iter().filter(|j| !other.contains(j)) {
            out.push(format!("joint {} {} ({} and {}): {what}", j.class, j.name, j.part0, j.part1));
        }
    }
    out
}

/// The instances whose children the copy lists in another order than the file, when that is all
/// that differs (Studio lists a Team Create place's children in another order once it was saved or
/// opened again, so it is rarely anyone's edit). `None`: nothing differs, or something else does
/// too; a duplicate with its source's `GateId`, which `changes` can't tell apart, as well.
pub(crate) fn order_only(file: &Tree, copy: &Tree) -> Option<Vec<String>> {
    let c = changes(&file.pruned(), &copy.pruned());
    let only = !c.is_empty() && c.iter().all(|x| x["kind"] == "order") && file.same_content_any_order(copy);
    only.then(|| c.iter().filter_map(|x| x["path"].as_str().map(String::from)).collect())
}

/// The first few of `parents`, and how many more.
fn parents_words(parents: &[String]) -> String {
    let more = if parents.len() > 3 { format!(" and {} more", parents.len() - 3) } else { String::new() };
    format!("{}{more}", parents.iter().take(3).cloned().collect::<Vec<_>>().join(", "))
}

/// A pull's one warning about the units (`(id, parents)`) whose file it left alone because only
/// the order of children differs; `None` when there are none.
fn order_warning(units: &[(String, Vec<String>)]) -> Option<String> {
    match units {
        [] => None,
        [(id, parents)] => Some(format!("{id}: the copy holds {}'s children in another order than the file; the file keeps its order (gate world push puts it back)", parents_words(parents))),
        many => Some(format!(
            "the copy holds children in another order than the file in {} units, under: {}; the files keep their order (gate world push puts it back)",
            many.len(),
            many.iter().map(|(id, parents)| format!("{id} ({})", parents_words(parents))).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// `gate world status`'s line under a `clean` unit whose children the copy lists in another order
/// (`order_only`). It can't tell whose order is the newer one, so it says what each command does.
fn reordered_words(id: &str, parents: &[String]) -> String {
    format!("  (but for the order of children under {}, which Studio often changes by itself: a pull keeps the file's order, gate world push {id} puts it in the copy)\n", parents_words(parents))
}

/// What a unit's status means, in words. Commands name the unit: a bare one takes every unit.
fn status_words(id: &str, state: &str) -> String {
    match state {
        "clean" => "clean: the copy holds what the file holds".into(),
        "ahead" => format!("the file changed (merge, checkout) and the copy didn't: gate world push {id}"),
        "editedInCopy" => format!("edited in the copy since the last pull or push: gate world pull {id}"),
        "differs" => "the copy and the file differ: pull what you built, or push the file".into(),
        "notPulled" => format!("in the copy, no file yet: gate world pull {id}"),
        "missingInCopy" => format!("file only, not in the copy: gate world push {id}"),
        "nowhere" => "declared, but in neither the copy nor a file".into(),
        _ => "no copy (gate copy new)".into(),
    }
}

/// What a pull writes for one unit once every unit has read.
struct PullWrite {
    id: String,
    /// `None`: the file stays (same bytes, the same unit outside what Studio regenerates, or only
    /// children in another order).
    bytes: Option<Vec<u8>>,
    refs: Vec<OutRef>,
    joints: Vec<super::files::Joint>,
}

pub(crate) fn exit_of(units: &[Value]) -> i32 {
    if units.iter().any(|u| u["state"] == "failed") {
        1
    } else if units.iter().any(|u| matches!(u["state"].as_str(), Some("missing" | "refused" | "drift" | "notApplied"))) {
        2
    } else {
        0
    }
}

pub(crate) fn units_text(verb: &str, units: &[Value], warnings: &[String]) -> String {
    let mut t = String::new();
    for u in units {
        let id = u["id"].as_str().unwrap_or("?");
        let state = u["state"].as_str().unwrap_or("?");
        t.push_str(&format!("{id}: {state}"));
        if let Some(n) = u["instances"].as_u64() {
            t.push_str(&format!(" ({n} instances, {} bytes)", u["bytes"]));
        }
        if let Some(n) = u["ops"].as_u64() {
            t.push_str(&format!(", {n} op(s)"));
        }
        if let Some(w) = u["whole"].as_str() {
            t.push_str(&format!(", whole unit ({w})"));
        }
        if u["replacedWhole"] == true && u["whole"].is_null() {
            t.push_str(", then replaced whole (sibling order)");
        }
        t.push('\n');
        if let Some(e) = u["error"].as_str() {
            t.push_str(&format!("  {e}\n"));
        }
        for r in u["refused"].as_array().into_iter().flatten() {
            t.push_str(&format!("  refused {}: {}\n", r["path"].as_str().unwrap_or("?"), r["why"].as_str().unwrap_or("")));
        }
        for p in u["plan"].as_array().into_iter().flatten().take(40) {
            t.push_str(&format!("  {}\n", p.as_str().unwrap_or("")));
        }
        let changes = u["changes"].as_array().cloned().unwrap_or_default();
        for c in changes.iter().take(40) {
            t.push_str(&format!("  {}\n", c.as_str().unwrap_or("")));
        }
        if changes.len() > 40 {
            t.push_str(&format!("  ... {} more\n", changes.len() - 40));
        }
        for r in u["refs"].as_array().into_iter().flatten() {
            t.push_str(&format!("  ref {}.{} -> {}\n", r["instance"].as_str().unwrap_or("?"), r["property"].as_str().unwrap_or("?"), r["target"].as_str().unwrap_or("?")));
        }
        for f in u["failed"].as_array().into_iter().flatten() {
            t.push_str(&format!("  not applied: {} {}: {}\n", f["op"].as_str().unwrap_or(""), f["path"].as_str().unwrap_or(""), f["reason"].as_str().unwrap_or("")));
        }
    }
    if t.is_empty() {
        t = format!("nothing to {verb}\n");
    }
    for w in warnings {
        t.push_str(&format!("WARNING: {w}\n"));
    }
    t
}

/// `gate world pull [unit...]`: serialize units in the copy into `world/units/<id>.rbxm`.
/// (`--from shared` is [`pull_shared`], which `main` runs under the land lease.)
pub fn pull(ctx: &Ctx, ids: &[String]) -> Out {
    let run = || -> Result<Out, String> {
        let (world, mut decls) = world_of(ctx)?;
        let p = pick_both(&world, &decls, ids)?;
        // built units (D7): records only for units named; a bad declaration stops here, before
        // any copy job
        let named: Vec<String> = p.units.iter().map(|u| u.id.clone()).collect();
        let prepared = if ids.is_empty() { None } else { super::built::record_for(&world, &named)? };
        let copy = copy_for(ctx)?;
        let (mut units, mut warnings) = if p.units.is_empty() { (vec![], vec![]) } else { pull_units(ctx.port, &copy, &world, &mut decls, &p.units, false)? };
        if !p.units.is_empty() && !units.iter().any(|u| u["state"] == "failed") {
            world.save_units(&decls)?;
            if let Some(prep) = &prepared {
                // the pull is saved: a record that can't be written is a warning, never an error
                // that hides what was pulled
                warnings.extend(write_records(prep, &world, &mut units));
            }
        }
        if ids.is_empty() && !p.units.is_empty() {
            let builds = super::built::declared_builds(&world.project);
            if !builds.is_empty() {
                warnings.push(format!(
                    "a pull of everything records no builds, so these built units still read as stale or never built: {}. Rebuild each in your copy with its builder, then pull it by name (gate world pull <unit>) to record what it was built from",
                    builds.join(", ")
                ));
            }
        }
        let mut code = exit_of(&units);
        let mut v = json!({"copy": copy, "units": units});
        let mut ttext = String::new();
        warnings.extend(p.warnings);
        if !p.boxes.is_empty() {
            let (t, w) = terrain_half(!p.units.is_empty(), super::terrain_cli::pull(ctx.port, &copy, &p.terrain, &p.boxes))?;
            warnings.extend(w);
            code = combine(code, super::terrain_cli::exit_of(&t));
            ttext = super::terrain_cli::text(&t);
            v["terrain"] = t;
        }
        warnings.extend(world.ensure_git()?.into_iter().map(|w| format!("git: {w}")));
        let text = if units.is_empty() { ttext + &units_text("pull", &[], &warnings).replace("nothing to pull\n", "") } else { units_text("pull", &units, &warnings) + &ttext };
        v["warnings"] = json!(warnings);
        v["exitCode"] = json!(code);
        Ok(Out { code, v, text })
    };
    run().unwrap_or_else(|e| Out::err(1, e))
}

/// Why `gate world pull --from shared` can't start in this worktree: `ids` must name units (no
/// terrain, at least one), and the world folder must hold nothing uncommitted (the pull writes
/// there for review). Checked before the land lease is taken. `Err((exit code, words))`.
pub fn pull_shared_check(ctx: &Ctx, ids: &[String]) -> Result<(), (i32, String)> {
    if ids.is_empty() {
        return Err((1, "gate world pull --from shared takes the unit ids to pull (it serializes each in a person's Studio): name them, e.g. gate world pull shelf --from shared".into()));
    }
    if let Some(t) = ids.iter().find(|i| super::terrain::selector(i).is_some() && !declares(&ctx.project, i)) {
        return Err((1, format!("{t}: terrain doesn't pull from the shared place; with the person's yes, gate world adopt {t} --shared takes the shared place's boxes into git")));
    }
    let (world, decls) = world_of(ctx).map_err(|e| (1, e))?;
    pick(&decls, ids).map_err(|e| (1, e))?;
    world_dirty(&world).map_err(|e| (1, e))?.map_or(Ok(()), |d| Err((2, dirty_words(&world, &d))))
}

/// The refusal of a pull from the shared place into a world folder with the changes `d`.
fn dirty_words(world: &World, d: &str) -> String {
    format!("{} has uncommitted changes, and the pull would mix the shared place's bytes into them: commit or stash them first, then pull again
{d}", world.dir.display())
}

/// What `git status` lists under the world folder, `None` when it is clean.
fn world_dirty(world: &World) -> Result<Option<String>, String> {
    let dirty = crate::land::git(&world.dir, &["status", "--porcelain", "--", "."])?;
    Ok((!dirty.trim().is_empty()).then(|| dirty.trim_end().to_string()))
}

/// `gate world pull <unit...> --from shared`, the world half (`main` holds the land lease
/// `lease` = `{name, landId}`, checked [`pull_shared_check`] first, and gives the lease back):
/// the shared place's live units into the worktree's files and sidecars. The plugin gives
/// id-less instances (a person's hand-added parts) ids in the shared place first, by ordinal
/// inheritance from the worktree's file (design 3.2), in one recording, only while `lease` is
/// the lease the place holds; a unit holding a duplicated `GateId` is refused whole and nothing
/// is set. Never moves the landed record or commits (roadmap D15): the files stay for review.
/// Returns the units (as `pull`'s JSON) and warnings.
pub fn pull_shared(ctx: &Ctx, place: u64, ids: &[String], lease: Value) -> Result<(Vec<Value>, Vec<String>), String> {
    let (world, mut decls) = world_of(ctx)?;
    let picked = pick(&decls, ids)?;
    let (code, mut warnings) = match crate::project::load(&world.project) {
        Ok(d) => (Some(d), vec![]),
        Err(e) => (None, vec![format!("the project didn't read ({e}), so scripts in units weren't checked against the code it delivers; fix it and pull again")]),
    };
    let target = json!({"place": place, "shared": true, "kind": "pull", "gate": env!("CARGO_PKG_VERSION"), "lease": lease});
    // keep_order false: the file takes live's child order too, so it equals live byte for byte
    let (mut units, w) = pull_from(ctx.port, &target, &format!("place {place}"), &world, &mut decls, &picked, false, false, code.as_ref())?;
    warnings.extend(w);
    let mut settled = false;
    for u in units.iter_mut() {
        let id = u["id"].as_str().unwrap_or("").to_string();
        let declared = picked.iter().find(|d| d.id == id).map(|d| d.path.clone()).unwrap_or_default();
        if let Some(now) = decls.iter().find(|d| d.id == id).map(|d| d.path.clone()).filter(|p| *p != declared) {
            // units.json keeps the landed path: the land's stamp is for that one
            warnings.push(format!("{id}: the shared place holds it at {now}, not at {declared} as units.json says, so every gate land refuses it (a land never moves a unit). Either set its path in world/units.json to {now} and commit that with the pulled files (the next land then finds it already there), or, with the person's yes, move it back to {declared} in the shared Studio"));
        } else if u["state"] == "pulled" {
            settled = true;
        }
        if u["state"] == "pulled" {
            warnings.push(format!("{id}'s file is now what the shared place holds; push it into your copy (gate world push {id} --force) before building on it there"));
        }
    }
    if units.iter().any(|u| u["state"] == "pulled") {
        let then = if settled { "; the next gate land from main then finds nothing to do for the units that are where units.json says" } else { "" };
        warnings.push(format!("nothing was committed: review the pulled files (git diff -- world) and commit them{then}"));
    }
    warnings.extend(world.ensure_git()?.into_iter().map(|w| format!("git: {w}")));
    Ok((units, warnings))
}

/// Text for `pull --from shared`.
pub fn pull_shared_text(units: &[Value], warnings: &[String]) -> String {
    units_text("pull", units, warnings)
}

/// Writes the build records of the pulled units `prep` covers (state `pulled` or `unchanged`:
/// a rebuild that gives the same bytes still records its new inputs, D7) and notes each in its
/// unit's JSON (`built`). Runs after the pull saved its files: a failure comes back as a
/// warning (and `built: {"written": false, "error"}`), never as an error hiding the pull.
fn write_records(prep: &super::built::Prepared, world: &World, units: &mut [Value]) -> Vec<String> {
    let pulled: Vec<String> = units.iter().filter(|u| matches!(u["state"].as_str(), Some("pulled" | "unchanged"))).filter_map(|u| u["id"].as_str().map(String::from)).collect();
    match prep.write(world, &pulled) {
        Ok(wrote) => {
            for (id, n, dirty) in wrote {
                if let Some(u) = units.iter_mut().find(|u| u["id"] == id.as_str()) {
                    u["built"] = json!({"written": true, "inputs": n, "dirty": dirty});
                }
            }
            vec![]
        }
        Err(e) => {
            let mine: Vec<String> = pulled.into_iter().filter(|p| prep.ids().any(|i| i == p)).collect();
            for u in units.iter_mut().filter(|u| u["id"].as_str().is_some_and(|i| mine.iter().any(|p| p == i))) {
                u["built"] = json!({"written": false, "error": e});
            }
            vec![format!(
                "the units are saved, but their build records weren't written ({e}), so {} still read as stale or never built: fix that, then gate world pull {} to write them",
                mine.join(", "),
                mine.join(" ")
            )]
        }
    }
}

/// `gate world stale [--all-places]`: built units whose recorded inputs differ from the
/// worktree's files (design `docs/design/built-units.md`). Git and files only: no copy, serve
/// or Studio. Exit 0 all fresh, 2 any stale or never built, 1 an error.
pub fn stale(ctx: &Ctx, all_places: bool) -> Out {
    match super::built::stale_worktree(&ctx.project, &ctx.cwd, all_places) {
        Ok(r) => Out { code: r.exit_code(), v: r.json(), text: r.text() },
        Err(e) => Out::err(1, e),
    }
}

/// `gate world stamp <unit>... | --all | --all-places [--force]`: records built units as current
/// at `HEAD` without a build (`built::stamp`). Git and files only: no copy, serve or Studio.
/// Exit 0 written, 2 refused (uncommitted files it reads, a unit file not at `HEAD`, a real
/// build's record without `--force`; nothing written), 1 an error.
pub fn stamp(ctx: &Ctx, ids: &[String], all: bool, all_places: bool, force: bool) -> Out {
    match super::built::stamp(&ctx.project, &ctx.cwd, ids, all, all_places, force) {
        Ok(r) => Out { code: 0, v: r.json(), text: r.text() },
        Err((code, e)) => Out::err(code, e),
    }
}

/// The exit code of a pull's units (1 a failure, 2 refused or missing, else 0).
pub fn pull_exit(units: &[Value]) -> i32 {
    exit_of(units)
}

/// `gate world adopt <unit> --shared`, the world half: marks the unit in the shared place (by its
/// declared path), gives its instances ids there and writes what the place holds into
/// `world/units/<id>.rbxm` and its sidecars. Returns the unit's pull summary (with `fp`, the
/// place's fingerprint, and `dir`, the world folder) and warnings. The caller holds the land
/// lease, commits and stamps.
pub fn adopt_shared(ctx: &Ctx, place: u64, id: &str) -> Result<(Value, Vec<String>), String> {
    let (world, mut decls) = world_of(ctx)?;
    let picked = pick(&decls, &[id.to_string()])?;
    // the adopt commit holds the world folder: it must hold nothing else
    let dirty = crate::land::git(&world.dir, &["status", "--porcelain", "--", "."])?;
    if !dirty.trim().is_empty() {
        return Err(format!("{} has uncommitted changes, and the adopt commit would take them along: commit or stash them first, then adopt
{}", world.dir.display(), dirty.trim_end()));
    }
    let target = json!({"place": place, "shared": true, "kind": "adopt", "gate": env!("CARGO_PKG_VERSION")});
    let (mut units, mut warnings) = pull_from(ctx.port, &target, &format!("place {place}"), &world, &mut decls, &picked, true, true, None)?;
    let mut u = units.remove(0);
    if u["state"] == "pulled" || u["state"] == "unchanged" {
        let file = world.unit_file(id);
        let bytes = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let t = Tree::read(&bytes)?;
        u["fp"] = json!(t.fingerprint());
        u["settled"] = json!(t.content_fp());
        world.save_units(&decls)?;
        warnings.extend(world.ensure_git()?.into_iter().map(|w| format!("git: {w}")));
    }
    u["dir"] = json!(world.dir);
    u["unitPath"] = json!(decls.iter().find(|d| d.id == id).map(|d| d.path.clone()));
    Ok((u, warnings))
}

// ---------------------------------------------------------------------------------------------
// add

/// `gate world add <path> [--id] [--class]`: declare a unit; when the copy has it, mark it and
/// pull it.
pub fn add(ctx: &Ctx, path: &str, id: Option<&str>, class: Option<&str>, owned: bool) -> Out {
    if let Some(range) = path.strip_prefix("terrain:") {
        return match World::find(&ctx.project) {
            Ok(world) => super::terrain_cli::add(ctx, &world, range),
            Err(e) => Out::err(1, e),
        };
    }
    let run = || -> Result<Out, String> {
        let (world, mut decls) = world_of(ctx)?;
        split_path(path)?;
        if path == "terrain" || path == "Workspace.Terrain" || path.starts_with("Workspace.Terrain.") {
            return Ok(Out::err(2, "terrain isn't a unit: it is declared in boxes of 128 studs, gate world add terrain:<x0_y0_z0>..<x1_y1_z1> (box units, e.g. terrain:0_0_0..1_0_1)"));
        }
        let id = id.map(String::from).unwrap_or_else(|| id_from_path(path));
        if !valid_unit_id(&id) {
            return Ok(Out::err(1, format!("{id:?} can't be a unit id: 1-40 of a-z, 0-9, _ and -, starting with a letter or digit (--id)")));
        }
        if id == super::terrain::PREFIX && !decls.iter().any(|d| d.id == id && d.path == path) {
            return Ok(Out::err(2, format!("a unit can't be called {id}: gate world commands take that word for the terrain boxes. Pick another with --id (e.g. --id terrain-rocks); nothing was declared")));
        }
        if let Some(d) = decls.iter().find(|d| d.id == id) {
            if d.path != path {
                return Ok(Out::err(2, format!("unit {id} is already declared at {}; pick another --id", d.path)));
            }
        } else if let Some(o) = overlapping(&decls, path, None) {
            return Ok(Out::err(
                2,
                format!("{path} is inside, above or at unit {} ({}): units don't nest (a unit's serialization holds everything in it). Declare a sibling, or split {} instead", o.id, o.path, o.id),
            ));
        }
        let decl = UnitDecl { id: id.clone(), path: path.to_string(), class: class.unwrap_or("").to_string(), owned, note: None };
        let mut warnings = vec![];
        let copy = match copy_for(ctx) {
            Ok(c) => Some(c),
            Err(e) if class.is_some() => {
                warnings.push(format!("declared only: {e}"));
                None
            }
            Err(e) => return Ok(Out::err(1, e)),
        };
        match decls.iter_mut().find(|d| d.id == id) {
            Some(d) => d.owned |= owned,
            None => decls.push(decl.clone()),
        }
        let mut units = vec![];
        // a declared build (gate.builds): checked before the copy job, recorded once pulled
        let prepared = if copy.is_some() { super::built::record_for(&world, std::slice::from_ref(&id))? } else { None };
        if let Some(copy) = &copy {
            let (u, w) = pull_units(ctx.port, copy, &world, &mut decls, std::slice::from_ref(&decl), true)?;
            warnings.extend(w);
            if u[0]["state"] == "missing" {
                if class.is_none() {
                    return Ok(Out::err(
                        2,
                        format!(
                            "nothing at {path} in copy {copy} ({}): build it there first (then gate world add again), or pass --class <ClassName> to only declare it; nothing was declared",
                            u[0]["error"].as_str().unwrap_or("")
                        ),
                    ));
                }
                warnings.push(format!("declared only: {} (build it in the copy, then gate world pull {id})", u[0]["error"].as_str().unwrap_or("")));
            } else if u[0]["state"] != "pulled" && u[0]["state"] != "unchanged" {
                // copy-made meshes or images: declared anyway, so gate world assets can take it
                // (its `error` says so)
                if u[0]["unuploaded"].is_array() {
                    world.save_units(&decls)?;
                    warnings.extend(world.ensure_git()?.into_iter().map(|w| format!("git: {w}")));
                }
                let code = exit_of(&u);
                let text = units_text("add", &u, &warnings);
                return Ok(Out { code, v: json!({"copy": copy, "units": u, "warnings": warnings, "exitCode": code}), text });
            }
            units = u;
        }
        // units.json first: a build whose inputs cover the world folder records what it holds now
        world.save_units(&decls)?;
        if let Some(prep) = &prepared {
            warnings.extend(write_records(prep, &world, &mut units));
        }
        warnings.extend(world.ensure_git()?.into_iter().map(|w| format!("git: {w}")));
        let decl = decls.iter().find(|d| d.id == id).cloned().unwrap();
        let text = format!("declared unit {} at {} [{}]{}\n{}", decl.id, decl.path, decl.class, if decl.owned { ", owned (gate land lands it)" } else { "" }, units_text("pull", &units, &warnings));
        Ok(Out { code: 0, v: json!({"unit": decl, "copy": copy, "units": units, "warnings": warnings, "exitCode": 0}), text })
    };
    run().unwrap_or_else(|e| Out::err(1, e))
}

// ---------------------------------------------------------------------------------------------
// reading the copy

pub(super) struct Live {
    pub found: bool,
    pub bytes: Option<Vec<u8>>,
    pub fp: Option<String>,
    pub stamp: Option<String>,
    pub why: Option<String>,
}

pub(super) fn read_live(port: u16, copy: &str, picked: &[UnitDecl]) -> Result<Vec<(UnitDecl, Live)>, String> {
    let spec: Vec<Value> = picked.iter().map(|u| json!({"id": u.id, "path": u.path})).collect();
    let report = run_job(port, &json!({"copy": copy, "kind": "read", "units": spec}))?;
    let job = report["job"].as_u64().unwrap_or(0);
    let rs = results(&report);
    let mut out = vec![];
    for u in picked {
        let r = result_for(&rs, &u.id).cloned().unwrap_or(Value::Null);
        if let Some(e) = r["error"].as_str() {
            return Err(format!("reading unit {} in copy {copy}: {e}", u.id));
        }
        let found = r["found"] == true;
        let bytes = if found { Some(fetch_blob(port, job, &u.id)?) } else { None };
        out.push((
            u.clone(),
            Live { found, bytes, fp: r["fp"].as_str().map(String::from), stamp: r["stamp"].as_str().map(String::from), why: r["why"].as_str().map(String::from) },
        ));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// push

/// One unit's work for an apply job: the spec the plugin gets, ours' bytes when the plugin
/// needs them, and ours' bytes to compare with afterwards.
pub(crate) struct Work {
    pub spec: Value,
    pub blob: bool,
    pub ours: Vec<u8>,
}

/// `gate world push [unit...] [terrain[:<range>]]`: make the copy's units, then its terrain
/// (slots, then boxes), match the worktree's files.
pub fn push(ctx: &Ctx, ids: &[String], dry_run: bool, force: bool) -> Out {
    let run = || -> Result<Out, String> {
        let (world, decls) = world_of(ctx)?;
        let p = pick_both(&world, &decls, ids)?;
        let copy = copy_for(ctx)?;
        let mut out = if p.units.is_empty() {
            Out { code: 0, v: json!({"copy": copy, "dryRun": dry_run, "units": [], "warnings": [], "exitCode": 0}), text: String::new() }
        } else {
            push_units(ctx, &world, &p.units, &copy, dry_run, force)?
        };
        let mut warnings = p.warnings;
        if !p.boxes.is_empty() {
            let (t, w) = terrain_half(!p.units.is_empty(), super::terrain_cli::push(ctx.port, &copy, &p.terrain, &p.boxes, dry_run, force))?;
            out.code = combine(out.code, super::terrain_cli::exit_of(&t));
            out.text.push_str(&super::terrain_cli::text(&t));
            warnings.extend(w);
            out.v["terrain"] = t;
            out.v["exitCode"] = json!(out.code);
        }
        for x in &warnings {
            out.text.push_str(&format!("WARNING: {x}\n"));
        }
        if let Some(list) = out.v["warnings"].as_array_mut() {
            list.extend(warnings.into_iter().map(Value::from));
        }
        Ok(out)
    };
    run().unwrap_or_else(|e| Out::err(1, e))
}

/// The units half of [`push`].
fn push_units(ctx: &Ctx, world: &World, picked: &[UnitDecl], copy: &str, dry_run: bool, force: bool) -> Result<Out, String> {
    let copy = copy.to_string();
    let run = || -> Result<Out, String> {
        let lives = read_live(ctx.port, &copy, picked)?;
        let mut units: Vec<Value> = vec![];
        let mut work: Vec<Work> = vec![];
        let mut warnings: Vec<String> = vec![];
        for (u, live) in &lives {
            let refs = world.load_refs(&u.id)?;
            let joints = world.load_joints(&u.id)?;
            let Some((ours_bytes, ours)) = read_tree(&world.unit_file(&u.id))? else {
                units.push(json!({"id": u.id, "state": "missing", "error": format!("{} has no file in the worktree ({}): gate world pull {} first", u.id, world.unit_file(&u.id).display(), u.id)}));
                continue;
            };
            if !live.found {
                if let Some(why) = &live.why {
                    units.push(json!({"id": u.id, "state": "refused", "error": why}));
                    continue;
                }
                units.push(json!({"id": u.id, "state": "planned", "ops": 1, "plan": [format!("insert the whole unit at {}", u.path)]}));
                work.push(Work { spec: json!({"id": u.id, "path": u.path, "insertUnit": true, "ops": [], "refs": refs, "joints": joints}), blob: true, ours: ours_bytes });
                continue;
            }
            let live_bytes = live.bytes.clone().unwrap_or_default();
            let lt = Tree::read(&live_bytes).map_err(|e| format!("the copy's serialization of {} didn't read: {e}", u.id))?;
            if lt.hash == ours.hash || lt.same_content(&ours) {
                units.push(json!({"id": u.id, "state": "unchanged", "ops": 0}));
                continue;
            }
            if let (Some(fp), Some(stamp)) = (&live.fp, &live.stamp) {
                if fp != stamp && !force {
                    let edits = texts(&changes(&ours.pruned(), &lt.pruned()));
                    units.push(json!({"id": u.id, "state": "refused", "changes": edits, "error": format!(
                        "{} was edited in copy {copy} since its last pull or push; pushing would replace those edits. Pull them first (gate world pull {}), or --force to replace them",
                        u.id, u.id)}));
                    continue;
                }
            }
            let p = plan(&lt.pruned(), &ours.pruned());
            let words: Vec<String> = match &p.whole {
                Some(w) => vec![format!("replace the whole unit: {w}")],
                None => p.ops.iter().map(op_words).collect(),
            };
            units.push(json!({"id": u.id, "state": "planned", "ops": p.ops.len().max(usize::from(p.whole.is_some())), "whole": p.whole, "plan": words}));
            work.push(Work {
                spec: json!({"id": u.id, "path": u.path, "ops": p.ops, "whole": p.whole.is_some(), "expectFp": live.fp, "refs": refs, "joints": if p.whole.is_some() { json!(joints) } else { json!([]) }}),
                blob: p.needs_blob(),
                ours: ours_bytes,
            });
        }
        if dry_run || work.is_empty() {
            let code = exit_of(&units);
            let text = units_text("push", &units, &[]);
            return Ok(Out { code, v: json!({"copy": copy, "dryRun": dry_run, "units": units, "warnings": warnings, "exitCode": code}), text });
        }
        // apply, then check the bytes; a unit that still differs (sibling order after an
        // insert or move) is replaced whole once, which a copy can always take
        let first = apply(ctx.port, &copy, &work)?;
        let again: Vec<Work> = work
            .iter()
            .filter(|w| {
                let id = w.spec["id"].as_str().unwrap_or("");
                first.get(id).is_some_and(|r| r.error.is_none() && r.after.as_deref().is_some_and(|a| !same_unit(a, &w.ours)) && w.spec["whole"] != true)
            })
            .map(|w| {
                let id = w.spec["id"].as_str().unwrap_or("");
                Work { spec: json!({"id": id, "path": w.spec["path"], "ops": [], "whole": true, "expectFp": first[id].fp, "refs": w.spec["refs"], "joints": world.load_joints(id).unwrap_or_default()}), blob: true, ours: w.ours.clone() }
            })
            .collect();
        let second = if again.is_empty() { BTreeMap::new() } else { apply(ctx.port, &copy, &again)? };
        for u in units.iter_mut() {
            let id = u["id"].as_str().unwrap_or("").to_string();
            let Some(r) = first.get(&id) else { continue };
            let ours = &work.iter().find(|w| w.spec["id"] == id.as_str()).unwrap().ours;
            let fin = second.get(&id).unwrap_or(r);
            // a whole-unit write that went in counts as one applied op (it reports no per-op
            // results): the insert of a missing unit, a planned whole replace, the second pass
            let spec = &work.iter().find(|w| w.spec["id"] == id.as_str()).unwrap().spec;
            let whole_first = usize::from((spec["insertUnit"] == true || spec["whole"] == true) && r.written);
            let second_pass = second.get(&id).map_or(0, |s| s.applied + usize::from(s.written));
            u["applied"] = json!(r.applied + whole_first + second_pass);
            u["failed"] = json!(r.failed);
            for w in fin.ref_warnings.iter() {
                warnings.push(format!("{id}: {w}"));
            }
            u["replacedWhole"] = json!(second.get(&id).is_some_and(|s| s.written) || (spec["whole"] == true && r.written));
            if let Some(e) = &fin.error {
                u["state"] = json!("failed");
                u["error"] = json!(e);
                continue;
            }
            let exact = fin.after.as_deref().is_some_and(|a| same_unit(a, ours));
            u["exact"] = json!(exact);
            // ops that failed are made good by the whole-unit pass when it lands exact
            let not_applied = !r.failed.is_empty() && !second.contains_key(&id);
            u["state"] = json!(if exact {
                "pushed"
            } else if not_applied {
                "notApplied"
            } else {
                "drift"
            });
            if !exact {
                if let (Some(a), Ok(ot)) = (fin.after.as_deref(), Tree::read(ours)) {
                    if let Ok(at) = Tree::read(a) {
                        u["changes"] = json!(texts(&changes(&ot.pruned(), &at.pruned())));
                    }
                }
                if not_applied {
                    u["error"] = json!("some ops weren't applied (reasons under failed) and the whole-unit pass didn't run: gate world push --force replaces the unit whole");
                } else {
                    u["error"] = json!("after the push the copy's unit still serializes differently from the file (shown under changes)");
                }
            }
        }
        let code = exit_of(&units);
        let text = units_text("push", &units, &warnings);
        Ok(Out { code, v: json!({"copy": copy, "dryRun": false, "units": units, "warnings": warnings, "exitCode": code}), text })
    };
    run()
}

/// Same unit, as far as the hash goes (packing aside) or, failing that, its content (derived
/// subtrees and the engine's caches aside).
pub(crate) fn same_unit(a: &[u8], b: &[u8]) -> bool {
    a == b
        || matches!((super::rbxm::unpacked_hash(a), super::rbxm::unpacked_hash(b)), (Ok(x), Ok(y)) if x == y)
        || matches!((Tree::read(a), Tree::read(b)), (Ok(x), Ok(y)) if x.same_content(&y))
}

pub(crate) struct Applied {
    pub applied: usize,
    pub failed: Vec<Value>,
    pub after: Option<Vec<u8>>,
    pub fp: Option<String>,
    pub error: Option<String>,
    /// Something of the unit was written before `error` (so it isn't "nothing changed").
    pub written: bool,
    /// References the plugin couldn't point again (their target is missing).
    pub ref_warnings: Vec<String>,
    /// Shared place: the serialization taken right after the write, before anything yielded
    /// (what a land stamps; `after` is the settled one).
    pub now: Option<Vec<u8>>,
    /// Shared place: the outside references the unit holds after the land.
    pub refs: Option<Vec<OutRef>>,
    /// Shared place: references a land meant to point that a person re-pointed meanwhile, left
    /// as they are (`{instance, property, path, ours, now}`).
    pub ref_contended: Vec<Value>,
    /// Shared place: attribute removals the plugin ran after the references (`afterRefs` ops,
    /// result `late`) and applied, as `(gid, name)`: `now` was taken before them.
    pub late: Vec<(String, String)>,
    /// Ops the plugin counted as done by leaving things as they are on purpose (an `order` op
    /// over welded unanchored parts), in words naming the parent.
    pub skipped: Vec<String>,
}

fn apply(port: u16, copy: &str, work: &[Work]) -> Result<BTreeMap<String, Applied>, String> {
    Ok(apply_job(port, &json!({"copy": copy}), "apply", work)?)
}

/// Runs an apply job (`target` is `{copy}` or `{place, shared: true, gate}`) and collects each
/// unit's results and its serialization afterwards.
pub(crate) fn apply_job(port: u16, target: &Value, kind: &str, work: &[Work]) -> Result<BTreeMap<String, Applied>, JobError> {
    use base64::Engine;
    let mut blobs = serde_json::Map::new();
    let mut specs = vec![];
    for w in work {
        let mut s = w.spec.clone();
        s["blob"] = json!(w.blob);
        if w.blob {
            blobs.insert(w.spec["id"].as_str().unwrap_or("").to_string(), json!(base64::engine::general_purpose::STANDARD.encode(&w.ours)));
        }
        specs.push(s);
    }
    let mut body = target.clone();
    body["kind"] = json!(kind);
    body["units"] = json!(specs);
    body["blobs"] = Value::Object(blobs);
    let report = run_job(port, &body)?;
    let job = report["job"].as_u64().unwrap_or(0);
    let rs = results(&report);
    let mut out = BTreeMap::new();
    for w in work {
        let id = w.spec["id"].as_str().unwrap_or("").to_string();
        let r = result_for(&rs, &id).cloned().unwrap_or(json!({"error": "the plugin didn't report this unit"}));
        let ops = w.spec["ops"].as_array().cloned().unwrap_or_default();
        let mut failed = vec![];
        let mut applied = 0;
        let mut late = vec![];
        let mut skipped = vec![];
        for (i, x) in r["results"].as_array().into_iter().flatten().enumerate() {
            if x["ok"] == true {
                applied += 1;
                let op = ops.get(i).unwrap_or(&Value::Null);
                if let Some(why) = x["skipped"].as_str() {
                    let path = op["path"].as_str().or(op["gid"].as_str()).unwrap_or("?");
                    skipped.push(if op["op"] == "order" {
                        format!("main's child order under {path} wasn't put back ({why}): taking those parts out and back in would let Studio move them a little. Put the order right in Studio if it matters")
                    } else {
                        format!("{} left as it is ({why})", op_words(op))
                    });
                }
                if x["late"] == true && op["op"] == "attr" && op["afterRefs"] == true {
                    late.push((op["gid"].as_str().unwrap_or("").to_string(), op["name"].as_str().unwrap_or("").to_string()));
                }
            } else {
                let op = ops.get(i).cloned().unwrap_or(Value::Null);
                failed.push(json!({"op": op["op"], "path": op["path"].as_str().or(op["gid"].as_str()), "prop": op["prop"], "reason": x["reason"]}));
            }
        }
        // past the write: a failure here is this unit's, never the job's (what was written
        // stays reported, so a land can still stamp the others)
        let mut error = r["error"].as_str().map(String::from);
        let written = r["written"] == true || r["blob"] == true;
        let after = if r["blob"] == true {
            match fetch_blob(port, job, &id) {
                Ok(b) => Some(b),
                Err(e) => {
                    error.get_or_insert(format!("the unit's serialization after the write didn't arrive ({e})"));
                    None
                }
            }
        } else {
            None
        };
        let now = if target.get("shared") == Some(&json!(true)) && written { fetch_blob(port, job, &format!("{id}~written")).ok() } else { None };
        let refs = r.get("refs").filter(|v| v.is_array()).and_then(|v| serde_json::from_value(v.clone()).ok());
        let ref_warnings = r["refWarnings"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
        let ref_contended = r["refsContended"].as_array().cloned().unwrap_or_default();
        out.insert(id, Applied { applied, failed, after, fp: r["fp"].as_str().map(String::from), error, written, ref_warnings, now, refs, ref_contended, late, skipped });
    }
    Ok(out)
}

/// An op in words, for `--dry-run`.
pub(crate) fn op_words(o: &Value) -> String {
    let gid = o["gid"].as_str().unwrap_or("?");
    let path = o["path"].as_str().unwrap_or(gid);
    match o["op"].as_str().unwrap_or("") {
        "insert" => format!("insert {path} [{}]", o["class"].as_str().unwrap_or("")),
        "delete" => format!("delete {path} [{}]", o["class"].as_str().unwrap_or("")),
        "move" => format!("move {path} under {}", o["parent"].as_str().unwrap_or("?")),
        "replace" => format!("replace {path} [{}] (a property ops can't set differs)", o["class"].as_str().unwrap_or("")),
        "set" => format!("set {gid}.{}", o["prop"].as_str().unwrap_or("?")),
        "attr" => format!("set attribute {gid}@{}", o["name"].as_str().unwrap_or("?")),
        "pivot" => format!("move {path} (its pivot, and what it generated with it)"),
        "tags" => format!("set tags of {gid} to {}", o["value"]),
        "pair" => format!("give {path} (added by hand in the shared place too) main's id {gid}"),
        "order" => format!("put {path}'s children back in order"),
        other => format!("{other} {path}"),
    }
}

// ---------------------------------------------------------------------------------------------
// status, diff, textconv

/// `gate world status [unit...]`: per unit, the worktree file against the copy.
/// What `coord_retired` says about `project` (the project file must exist); Ok((retired, warning)).
fn coord_of(project: &Path) -> Result<(bool, Option<String>), String> {
    let text = std::fs::read_to_string(project).map_err(|e| format!("project file {}: {e}. Run in the project folder or pass --project <file>", project.display()))?;
    coord_retired(&text, &project.display().to_string())
}

/// `gate world coord`: whether this place has retired Coord for world edits (`"gate":
/// {"coordRetired": true}` in the project file). Reads only the project file: no copy, no serve.
pub fn coord(ctx: &Ctx) -> Out {
    let (retired, warning) = match coord_of(&ctx.project) {
        Ok(r) => r,
        Err(e) => return Out::err(1, e),
    };
    let mut text = if retired {
        "Coord is retired for world edits in this place: build in your copy as units, terrain boxes or service values and land them, with no Coord claims. What gate doesn't carry yet (terrain outside declared boxes, service values the project doesn't name) still goes live under Coord claims, with the person's yes, and so does a hot-fix they say yes to\n".to_string()
    } else {
        "Coord still guards live world edits in this place. With a world folder (gate.world) those are only hot-fixes the person says yes to: build world in your copy as units, terrain boxes or service values and land them (what already stands in the shared place: gate world adopt <unit> --shared, with their yes). Without one, world is edited live in the shared place under Coord claims\n".to_string()
    };
    let mut v = json!({"project": ctx.project.display().to_string(), "coordRetired": retired, "exitCode": 0});
    if let Some(w) = warning {
        text.push_str(&format!("WARNING: {w}\n"));
        v["warnings"] = json!([w]);
    }
    Out { code: 0, v, text }
}

pub fn status(ctx: &Ctx, ids: &[String]) -> Out {
    let run = || -> Result<Out, String> {
        let (world, decls) = world_of(ctx)?;
        let p = pick_both(&world, &decls, ids)?;
        let picked = p.units.clone();
        let copy = copy_for(ctx).ok();
        let lives = match &copy {
            _ if picked.is_empty() => vec![],
            Some(c) => read_live(ctx.port, c, &picked)?,
            None => vec![],
        };
        let mut units = vec![];
        for u in &picked {
            let file = read_tree(&world.unit_file(&u.id))?;
            let live = lives.iter().find(|(d, _)| d.id == u.id).map(|(_, l)| l);
            let mut v = json!({"id": u.id, "path": u.path, "class": u.class, "owned": u.owned, "refs": world.load_refs(&u.id)?,
                "file": file.as_ref().map(|(b, t)| json!({"bytes": b.len(), "hash": t.hash, "fingerprint": t.fingerprint(), "instances": t.nodes.len(), "derived": t.derived_count()}))});
            let state = match (&file, live) {
                (_, None) => "noCopy",
                (None, Some(l)) if l.found => "notPulled",
                (None, Some(_)) => "nowhere",
                (Some(_), Some(l)) if !l.found => {
                    if let Some(w) = &l.why {
                        v["error"] = json!(w);
                    }
                    "missingInCopy"
                }
                (Some((_, ft)), Some(l)) => {
                    let lt = Tree::read(l.bytes.as_deref().unwrap_or_default()).map_err(|e| format!("the copy's serialization of {} didn't read: {e}", u.id))?;
                    v["copy"] = json!({"bytes": l.bytes.as_ref().map(Vec::len), "hash": lt.hash, "instances": lt.nodes.len()});
                    if lt.hash == ft.hash || lt.same_content(ft) {
                        "clean"
                    } else if let Some(parents) = order_only(ft, &lt) {
                        v["reordered"] = json!(parents);
                        "clean"
                    } else {
                        v["changes"] = json!(texts(&changes(&ft.pruned(), &lt.pruned())));
                        match (&l.fp, &l.stamp) {
                            (Some(f), Some(s)) if f == s => "ahead",
                            (_, Some(_)) => "editedInCopy",
                            _ => "differs",
                        }
                    }
                }
            };
            v["state"] = json!(state);
            units.push(v);
        }
        let mut text = String::new();
        for u in &units {
            let owned = if u["owned"] == true { ", owned" } else { "" };
            let id = u["id"].as_str().unwrap_or("?");
            text.push_str(&format!("{id} ({}{owned}): {}\n", u["path"].as_str().unwrap_or("?"), status_words(id, u["state"].as_str().unwrap_or(""))));
            for r in u["refs"].as_array().into_iter().flatten() {
                text.push_str(&format!("  ref {}.{} -> {}\n", r["instance"].as_str().unwrap_or("?"), r["property"].as_str().unwrap_or("?"), r["target"].as_str().unwrap_or("?")));
            }
            if let Ok(parents) = serde_json::from_value::<Vec<String>>(u["reordered"].clone()) {
                text.push_str(&reordered_words(id, &parents));
            }
            if let Some(e) = u["error"].as_str() {
                text.push_str(&format!("  {e}\n"));
            }
            for c in u["changes"].as_array().into_iter().flatten().take(20) {
                text.push_str(&format!("  {}\n", c.as_str().unwrap_or("")));
            }
        }
        let mut warnings = p.warnings.clone();
        let (retired, coord_warning) = coord_of(&world.project)?;
        warnings.extend(coord_warning);
        if retired {
            text.push_str("Coord retired here (gate.coordRetired): world edits land through gate, no Coord claims (except what gate doesn't carry yet and hot-fixes: gate world coord)\n");
        }
        let mut v = json!({"copy": copy, "units": units, "coordRetired": retired, "exitCode": 0});
        let mut code = 0;
        if !p.boxes.is_empty() {
            let (t, _) = terrain_half(!picked.is_empty(), super::terrain_cli::status(ctx.port, copy.as_deref(), &p.terrain, &p.boxes).map(|t| (t, vec![])))?;
            if t["error"].is_string() {
                code = 1;
                v["exitCode"] = json!(1);
            }
            text.push_str(&super::terrain_cli::status_text(&t));
            v["terrain"] = t;
        }
        if !warnings.is_empty() {
            text.push_str(&warnings.iter().map(|w| format!("WARNING: {w}\n")).collect::<String>());
            v["warnings"] = json!(warnings);
        }
        Ok(Out { code, v, text })
    };
    run().unwrap_or_else(|e| Out::err(1, e))
}

/// `gate world diff [unit...]` (the copy against the worktree's files) or `gate world diff
/// <a.rbxm> <b.rbxm>`: what changed, keyed by `GateId`, in words. Read-only.
pub fn diff(ctx: &Ctx, args: &[String]) -> Out {
    let run = || -> Result<Out, String> {
        if args.len() == 2 && args.iter().all(|a| a.to_lowercase().ends_with(".rbxm")) {
            let (a, b) = (read_tree(&ctx.cwd.join(&args[0]))?, read_tree(&ctx.cwd.join(&args[1]))?);
            let (Some((_, a)), Some((_, b))) = (a, b) else { return Ok(Out::err(1, "both files must exist")) };
            let c = changes(&a.pruned(), &b.pruned());
            let text = if c.is_empty() { "no changes\n".to_string() } else { texts(&c).join("\n") + "\n" };
            return Ok(Out { code: 0, v: json!({"changes": c, "exitCode": 0}), text });
        }
        let (world, decls) = world_of(ctx)?;
        let picked = pick(&decls, args)?;
        let copy = copy_for(ctx)?;
        let lives = read_live(ctx.port, &copy, &picked)?;
        let mut units = vec![];
        let mut text = String::new();
        for (u, l) in &lives {
            let file = read_tree(&world.unit_file(&u.id))?;
            let c = match (&file, l.bytes.as_deref()) {
                (Some((_, f)), Some(b)) => changes(&f.pruned(), &Tree::read(b)?.pruned()),
                (None, Some(_)) => vec![json!({"kind": "added", "text": "in the copy only (no file yet)"})],
                (Some(_), None) => vec![json!({"kind": "removed", "text": "in the file only (not in the copy)"})],
                (None, None) => vec![],
            };
            let refs = world.load_refs(&u.id)?;
            text.push_str(&format!("{}{}:\n", u.id, if u.owned { " (owned)" } else { "" }));
            for t in texts(&c) {
                text.push_str(&format!("  {t}\n"));
            }
            for r in &refs {
                text.push_str(&format!("  ref {}.{} -> {}\n", r.instance, r.property, r.target));
            }
            units.push(json!({"id": u.id, "owned": u.owned, "refs": refs, "changes": c}));
        }
        Ok(Out { code: 0, v: json!({"copy": copy, "units": units, "exitCode": 0}), text })
    };
    run().unwrap_or_else(|e| Out::err(1, e))
}

/// `gate world textconv <file>`: the dump git diffs. A file gate can't read as a unit (cut
/// short, conflict-marked, from a newer Studio) still gives a line, with its size and hash:
/// a textconv that fails makes `git diff`, `git log -p` and `git show` die.
pub fn textconv(file: &Path) -> Result<String, String> {
    let b = std::fs::read(file).map_err(|e| format!("read {}: {e}", file.display()))?;
    if b.is_empty() {
        return Ok(String::new());
    }
    if let Some(t) = super::terrain::textconv(&b) {
        return Ok(t);
    }
    Ok(match Tree::read(&b) {
        Ok(t) => dump(&t),
        Err(e) => format!("(not a unit gate can read: {e}; {} bytes, sha256 {})
", b.len(), super::rbxm::sha256_hex(&b)),
    })
}

// ---------------------------------------------------------------------------------------------
// gate world assets (W9-assets route A, `super::assets`)

/// Who `gate world assets` uploads as, and where that came from: the flag, else the project's
/// `gate.assetCreator`, else `lookup` of the copy's source place (`place`, read only then).
/// `Err`: the refusal words.
pub(crate) fn choose_creator(
    flag: Option<super::assets::Creator>,
    project: Option<super::assets::Creator>,
    place: impl FnOnce() -> Option<u64>,
    lookup: &dyn Fn(u64) -> Result<super::assets::Creator, String>,
) -> Result<(super::assets::Creator, &'static str), String> {
    use super::assets::no_creator_words;
    if let Some(c) = flag {
        return Ok((c, "flag"));
    }
    if let Some(c) = project {
        return Ok((c, "project"));
    }
    match place().map(lookup) {
        Some(Ok(c)) => Ok((c, "owner")),
        Some(Err(e)) => Err(no_creator_words(Some(&e))),
        None => Err(no_creator_words(None)),
    }
}

/// `gate world assets --dry-run`: what each unit in the copy holds that would be uploaded as
/// `creator` (`from`: where that came from). One read job by path, which writes nothing (a pull
/// would give ids); `file`: `assets.json`, whose uploads that never swapped in aren't repeated.
fn assets_dry_run(port: u16, copy: &str, picked: &[UnitDecl], creator: super::assets::Creator, from: &str, file: &super::assets::AssetsFile) -> Result<Out, String> {
    let spec: Vec<Value> = picked.iter().map(|u| json!({"id": u.id, "path": u.path, "byPath": true})).collect();
    let report = run_job(port, &json!({"copy": copy, "kind": "read", "units": spec}))?;
    let rs = results(&report);
    let mut units = vec![];
    let mut lines = String::new();
    let mut would = 0;
    for u in picked {
        let r = result_for(&rs, &u.id).cloned().unwrap_or_else(|| json!({"error": "the plugin didn't report this unit"}));
        let (state, error) = if let Some(e) = r["error"].as_str() {
            ("failed", Some(e.to_string()))
        } else if r["found"] != true {
            ("missing", Some(r["why"].as_str().map(String::from).unwrap_or_else(|| format!("copy {copy} has no unit {} at {}", u.id, u.path))))
        } else if r["keptRefs"].is_null() {
            // a plugin that answers a read by path without these doesn't list the content either
            return Err(format!("the Gate plugin in copy {copy} is older than this gate and can't list what gate world assets would upload: run `gate plugin install`, then `gate studio down {copy}` and `gate studio up {copy}`"));
        } else if unuploaded_of(&r).is_empty() {
            ("nothing", None)
        } else {
            ("planned", None)
        };
        lines.push_str(&format!("{}: {state}\n", u.id));
        let mut v = json!({"id": u.id, "state": state, "uploads": []});
        if let Some(e) = error {
            lines.push_str(&format!("  {e}\n"));
            v["error"] = json!(e);
        } else {
            for mut x in unuploaded_of(&r) {
                let (path, prop) = (x["path"].as_str().unwrap_or("?").to_string(), x["property"].as_str().unwrap_or("?").to_string());
                let t = super::assets::upload_type(&prop);
                x["type"] = json!(t);
                // the same instance as the plugin's `Assets.known` tells it: by GateId when both have
                // one (a renamed part keeps it), else by path
                let same = |e: &super::assets::Entry| match (&e.gid, x["gid"].as_str()) {
                    (Some(a), Some(b)) => a == b,
                    _ => e.path == path,
                };
                let again = file.assets.iter().find(|e| e.unit == u.id && e.unswapped && e.creator == creator && !e.source.is_empty() && e.source != "unread" && same(e) && e.property == prop);
                match again {
                    Some(e) => {
                        x["assetId"] = json!(e.asset_id);
                        lines.push_str(&format!("  {path}.{prop}: {t}, uploaded before as asset {}: swapped in, or uploaded again if it changed since\n", e.asset_id));
                    }
                    None => {
                        would += 1;
                        lines.push_str(&format!("  {path}.{prop}: {t}\n"));
                    }
                }
                v["uploads"].as_array_mut().unwrap().push(x);
            }
        }
        units.push(v);
    }
    let whence = match from {
        "flag" => "from the flag",
        "project" => "from gate.assetCreator in the project file",
        _ => "the place's owner",
    };
    let text = format!("dry run: {would} upload(s) as {} ({whence}); nothing was uploaded or written\n{lines}", creator.words());
    let code = exit_of(&units);
    let v = json!({"copy": copy, "dryRun": true, "creator": creator.json(), "creatorFrom": from, "units": units, "wouldUpload": would, "warnings": [], "exitCode": code});
    Ok(Out { code, v, text })
}

/// How many uploads one assets job takes (the plugin asks again for the rest).
const ASSETS_PER_JOB: u64 = 40;

/// `gate world assets [unit...]`: in the copy, upload every copy-made mesh and image under the
/// units as Roblox assets owned by the experience's owner (`creator`, else the project's
/// `gate.assetCreator`, else `lookup` of the copy's source place), swap the asset ids in, pull
/// the units that changed and record the uploads in `world/assets.json` (kept even when some
/// fail, so the next run doesn't upload them twice). Exit 2 when an upload or swap failed.
/// `dry_run`: only what would be uploaded and as whom ([`assets_dry_run`]).
pub fn assets(ctx: &Ctx, ids: &[String], creator: Option<super::assets::Creator>, dry_run: bool, lookup: &dyn Fn(u64) -> Result<super::assets::Creator, String>) -> Out {
    use super::assets::{project_creator, upload_failure_words, AssetsFile, Entry};
    let run = || -> Result<Out, String> {
        let (world, mut decls) = world_of(ctx)?;
        if ids.iter().any(|i| super::terrain::selector(i).is_some()) {
            return Ok(Out::err(1, "terrain holds no meshes or images: gate world assets takes unit ids"));
        }
        let picked = pick(&decls, ids)?;
        let copy = copy_for(ctx)?;
        let project = project_creator(&world.project)?;
        let place = || crate::copies::Copies::open().and_then(|c| c.load()).ok().and_then(|reg| reg.copies.iter().find(|c| c.id == copy).map(|c| c.source_place)).filter(|p| *p != 0);
        let (creator, from) = match choose_creator(creator, project, place, lookup) {
            Ok(x) => x,
            Err(why) => return Ok(Out::err(2, why)),
        };
        let mut file = AssetsFile::load(&world.dir)?;
        if dry_run {
            return assets_dry_run(ctx.port, &copy, &picked, creator, from, &file);
        }
        let mut units_out: Vec<Value> = vec![];
        let mut warnings: Vec<String> = vec![];
        let mut touched: Vec<UnitDecl> = vec![];
        let mut failed = 0usize;
        let mut recorded = 0usize;
        // a job that failed (serve gave up, Studio reconnected, the queue refused): the run stops
        // there, keeping what earlier jobs uploaded and pulling the units they swapped
        let mut stopped: Option<String> = None;
        let mut unit_errors = false;
        // some job of this run reported
        let mut ran = false;
        for u in &picked {
            if stopped.is_some() {
                unit_errors = true;
                units_out.push(json!({"id": u.id, "state": "failed", "uploads": [], "error": "not tried: an earlier job failed; run gate world assets again"}));
                continue;
            }
            let mut uploads: Vec<Value> = vec![];
            let mut error: Option<String> = None;
            let mut fixed: Option<&str> = None;
            // what failed in this run (the plugin doesn't try it again before the next run)
            let mut skip: Vec<Value> = vec![];
            // a job at a time, until the plugin has none left (or a round makes no progress)
            let mut last_left = u64::MAX;
            loop {
                // uploads of the unit whose swap failed: the plugin swaps that id in again instead
                // of uploading the same source twice (never a swapped one: the fingerprint leaves
                // out UVs, normals and colours, so an edit of those would get the old asset)
                let known: Vec<Value> = file
                    .assets
                    .iter()
                    .filter(|e| e.unit == u.id && e.unswapped && e.creator == creator && !e.source.is_empty() && e.source != "unread")
                    .map(|e| json!({"path": e.path, "gid": e.gid, "property": e.property, "source": e.source, "assetId": e.asset_id}))
                    .collect();
                let body = json!({"copy": copy, "kind": "assets", "units": [{"id": u.id, "path": u.path, "creator": creator.spec(), "max": ASSETS_PER_JOB, "known": known, "skip": skip}]});
                let report = match run_job(ctx.port, &body) {
                    Ok(r) => r,
                    // the first job refused (an older plugin, the copy down): nothing to keep
                    Err(e) if !ran => return Err(e.into()),
                    Err(e) => {
                        let e = String::from(e);
                        error = Some(e.clone());
                        stopped = Some(e);
                        break;
                    }
                };
                ran = true;
                let rs = results(&report);
                let Some(r) = result_for(&rs, &u.id) else {
                    error = Some("the plugin didn't report this unit".into());
                    break;
                };
                if r["found"] == false {
                    fixed = Some("missing");
                    error = Some(r["why"].as_str().map(String::from).unwrap_or_else(|| format!("copy {copy} has no unit {} at {}", u.id, u.path)));
                    break;
                }
                if let Some(e) = r["refused"].as_str() {
                    fixed = Some("refused");
                    error = Some(e.to_string());
                    break;
                }
                if let Some(e) = r["error"].as_str() {
                    error = Some(e.to_string());
                    break;
                }
                let list = r["uploads"].as_array().cloned().unwrap_or_default();
                let mut progress = false;
                let mut new_ids = false;
                for x in &list {
                    let mut x = x.clone();
                    if let Some(id) = x["assetId"].as_u64() {
                        progress = true;
                        file.put(Entry {
                            unit: u.id.clone(),
                            gid: x["gid"].as_str().map(String::from),
                            path: x["path"].as_str().unwrap_or("").to_string(),
                            property: x["property"].as_str().unwrap_or("").to_string(),
                            kind: x["type"].as_str().unwrap_or("").to_string(),
                            asset_id: id,
                            creator,
                            source: x["source"].as_str().unwrap_or("").to_string(),
                            unswapped: x["swapped"] != true,
                        });
                        new_ids = true;
                        if x["reused"] != true {
                            recorded += 1;
                        }
                    }
                    if let Some(e) = x["error"].as_str() {
                        failed += 1;
                        skip.push(json!({"path": x["path"], "property": x["property"]}));
                        let words = if x["assetId"].is_u64() { e.to_string() } else { upload_failure_words(e, creator) };
                        x["error"] = json!(words);
                    }
                    uploads.push(x);
                }
                // save what was uploaded at once: a later failure mustn't lose an asset id
                if new_ids {
                    file.save(&world.dir)?;
                }
                let left = r["left"].as_u64().unwrap_or(0);
                if left == 0 || !progress || left >= last_left {
                    if left > 0 {
                        warnings.push(format!("{}: {left} upload(s) not tried (the last job made no progress); run gate world assets {} again", u.id, u.id));
                    }
                    break;
                }
                last_left = left;
            }
            let swapped = uploads.iter().any(|x| x["swapped"] == true);
            if swapped {
                touched.push(u.clone());
            }
            // uploaded: something was swapped in (an upload's own error says what wasn't); failed:
            // nothing was, and the unit's error or its uploads' errors say why
            let state = match fixed {
                Some(s) => s,
                None if swapped && error.is_none() => "uploaded",
                None if error.is_some() || uploads.iter().any(|x| x["error"].is_string()) => "failed",
                None => "nothing",
            };
            if error.is_some() && fixed.is_none() {
                unit_errors = true;
            }
            let mut v = json!({"id": u.id, "state": state, "uploads": uploads});
            if let Some(e) = error {
                v["error"] = json!(e);
            }
            units_out.push(v);
        }
        if let Some(e) = &stopped {
            warnings.push(format!("a job failed ({e}): the uploads before it are recorded in {}; run gate world assets again for the rest", AssetsFile::path(&world.dir).display()));
        }
        // the units now hold asset ids: pull them, then give the entries their GateIds. A pull
        // that fails is said, not thrown: a rerun doesn't find swapped content again, so it
        // wouldn't pull them either
        let mut pulled = vec![];
        let mut pull_failed = false;
        if !touched.is_empty() {
            match pull_units(ctx.port, &copy, &world, &mut decls, &touched, false) {
                Ok((p, w)) => {
                    warnings.extend(w);
                    if !p.iter().any(|u| u["state"] == "failed") {
                        world.save_units(&decls)?;
                    }
                    // (a refused or failed pull left the file as it was: there the copy's paths may
                    // name other instances, so those entries wait for the next pull)
                    let written = |id: &str| p.iter().any(|x| x["id"] == id && matches!(x["state"].as_str(), Some("pulled" | "unchanged")));
                    for u in touched.iter().filter(|u| written(&u.id)) {
                        if let Some((_, t)) = read_tree(&world.unit_file(&u.id))? {
                            file.fill_gids(&u.id, &t);
                        }
                    }
                    file.save(&world.dir)?;
                    pulled = p;
                }
                Err(e) => {
                    pull_failed = true;
                    let ids: Vec<&str> = touched.iter().map(|u| u.id.as_str()).collect();
                    warnings.push(format!("the swapped units weren't pulled ({e}): run gate world pull {}", ids.join(" ")));
                }
            }
        }
        let mut code = if unit_errors || pull_failed { 1 } else if failed > 0 || units_out.iter().any(|u| u["state"] == "missing" || u["state"] == "refused") { 2 } else { 0 };
        code = combine(code, exit_of(&pulled));
        let mut text = String::new();
        for u in &units_out {
            text.push_str(&format!("{}: {}
", u["id"].as_str().unwrap_or("?"), u["state"].as_str().unwrap_or("?")));
            if let Some(e) = u["error"].as_str() {
                text.push_str(&format!("  {e}
"));
            }
            for x in u["uploads"].as_array().into_iter().flatten() {
                match (x["assetId"].as_u64(), x["error"].as_str()) {
                    (Some(id), None) => text.push_str(&format!("  {}.{}: asset {id} ({})
", x["path"].as_str().unwrap_or("?"), x["property"].as_str().unwrap_or("?"), x["how"].as_str().unwrap_or("set"))),
                    (_, Some(e)) => text.push_str(&format!("  {}.{}: {e}
", x["path"].as_str().unwrap_or("?"), x["property"].as_str().unwrap_or("?"))),
                    _ => {}
                }
            }
        }
        if !pulled.is_empty() {
            text.push_str(&units_text("pull", &pulled, &[]));
        }
        if recorded > 0 {
            warnings.push(format!("new assets are moderated before other accounts can load them: the shared place shows them empty until then. Commit {} with the units", AssetsFile::path(&world.dir).display()));
        }
        for w in &warnings {
            text.push_str(&format!("WARNING: {w}
"));
        }
        let v = json!({
            "copy": copy, "creator": creator.json(), "creatorFrom": from, "units": units_out, "pulled": pulled,
            "assetsFile": AssetsFile::path(&world.dir), "recorded": recorded, "warnings": warnings, "exitCode": code,
        });
        Ok(Out { code, v, text })
    };
    run().unwrap_or_else(|e| Out::err(1, e))
}

#[cfg(test)]
mod tests {
    /// A pull's refusal of content that isn't uploaded names the remedy for where it was made.
    #[test]
    fn unuploaded_words_fit_a_copy_and_the_shared_place() {
        let list = [json!({"path": "Hut.Roof", "class": "MeshPart", "property": "MeshContent", "kind": "Object"})];
        let copy = unuploaded_words("hut", &list, false, false);
        assert!(copy.contains("made in the copy") && copy.contains("Object MeshContent at Hut.Roof") && copy.contains("Run gate world assets hut first"), "{copy}");
        let shared = unuploaded_words("hut", &list, true, false);
        assert!(shared.contains("made in the shared place's Studio") && shared.contains("Object MeshContent at Hut.Roof") && !shared.contains("Run gate world assets"), "{shared}");
        let adopt = unuploaded_words("hut", &list, true, true);
        assert!(adopt.contains("an adopt would write them empty") && adopt.contains("nothing was committed or stamped"), "{adopt}");
        let add = unuploaded_words("hut", &list, false, true);
        assert!(add.starts_with("unit hut is declared, but nothing was pulled") && add.contains("Run gate world assets hut next") && !add.contains("nothing was written"), "{add}");
    }

    /// However many units only differ in the order of children, a pull says so in one line.
    #[test]
    fn a_pulls_order_warning_is_one_line() {
        let unit = |id: &str, parents: &[&str]| (id.to_string(), parents.iter().map(|p| p.to_string()).collect::<Vec<_>>());
        assert_eq!(order_warning(&[]), None);
        let one = order_warning(&[unit("hut", &["Hut"])]).unwrap();
        assert!(one.starts_with("hut: the copy holds Hut's children in another order than the file; the file keeps its order"), "{one}");
        let many = order_warning(&[unit("hut", &["Hut"]), unit("barn", &["Barn", "Barn.A", "Barn.B", "Barn.C", "Barn.D"])]).unwrap();
        assert!(many.contains("in 2 units, under: hut (Hut), barn (Barn, Barn.A, Barn.B and 2 more); the files keep their order") && !many.contains('\n'), "{many}");
    }

    /// Status names the unit in the commands it gives (a bare pull takes everyone's units), and
    /// doesn't call another child order nothing to do: the file's may be the newer one.
    #[test]
    fn status_commands_name_the_unit() {
        for (state, cmd) in [("ahead", "gate world push hut"), ("editedInCopy", "gate world pull hut"), ("notPulled", "gate world pull hut"), ("missingInCopy", "gate world push hut")] {
            assert!(status_words("hut", state).ends_with(cmd), "{state}");
        }
        let t = crate::world::terrain_cli::status_text(&json!({"boxes": [{"id": "0_0_0", "state": "editedInCopy"}], "slots": {"state": "notPulled"}}));
        assert!(t.contains("gate world pull terrain:0_0_0\n") && t.contains("gate world pull terrain\n"), "{t}");
        let w = reordered_words("hut", &["Hut".into()]);
        assert!(w.contains("children under Hut,") && w.contains("gate world push hut puts it in the copy") && !w.contains("nothing to do"), "{w}");
    }

    /// `gate world assets`'s creator: the flag, else the project's, else the place's owner from the
    /// lookup (asked only then), else refusal words; a failed lookup says why.
    #[test]
    fn assets_creator_falls_through_flag_project_owner() {
        use crate::world::assets::Creator;
        let never = |_: u64| -> Result<Creator, String> { panic!("looked up the owner") };
        assert_eq!(choose_creator(Some(Creator::User(1)), Some(Creator::Group(2)), || panic!("read the copy"), &never), Ok((Creator::User(1), "flag")));
        assert_eq!(choose_creator(None, Some(Creator::Group(2)), || panic!("read the copy"), &never), Ok((Creator::Group(2), "project")));
        let owner = |p: u64| -> Result<Creator, String> { if p == 7 { Ok(Creator::Group(70)) } else { Err("Roblox answered 403 for asset 8".into()) } };
        assert_eq!(choose_creator(None, None, || Some(7), &owner), Ok((Creator::Group(70), "owner")));
        let e = choose_creator(None, None, || Some(8), &owner).unwrap_err();
        assert!(e.contains("looking up the place's owner failed: Roblox answered 403") && e.contains("\"assetCreator\""), "{e}");
        let e = choose_creator(None, None, || None, &owner).unwrap_err();
        assert!(e.starts_with("gate doesn't know who owns the experience") && e.contains("--group <id>"), "{e}");
    }

    use super::*;
    use crate::project::{DInst, Desired};
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    /// Every copy job of one run carries the same hold; the real place's never do.
    #[test]
    fn copy_jobs_carry_this_runs_hold() {
        let a = with_hold(&json!({"copy": "c", "kind": "read", "units": []}));
        let b = with_hold(&json!({"copy": "c", "kind": "apply", "units": [], "terrain": {}}));
        assert!(a["hold"].as_str().is_some_and(|h| !h.is_empty()) && a["hold"] == b["hold"], "{a} {b}");
        assert!(with_hold(&json!({"place": 7, "shared": true, "kind": "read", "units": []})).get("hold").is_none());
    }

    fn key(p: &str) -> Vec<String> {
        p.split('.').map(String::from).collect()
    }

    /// Harbor > Code > (Script Door, ModuleScript Lib), Dock > LocalScript Lamp.
    fn harbor() -> Tree {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let m = dom.insert(root, InstanceBuilder::new("Model").with_name("Harbor"));
        let code = dom.insert(m, InstanceBuilder::new("Folder").with_name("Code"));
        dom.insert(code, InstanceBuilder::new("Script").with_name("Door"));
        dom.insert(code, InstanceBuilder::new("ModuleScript").with_name("Lib"));
        let dock = dom.insert(m, InstanceBuilder::new("Part").with_name("Dock"));
        dom.insert(dock, InstanceBuilder::new("LocalScript").with_name("Lamp"));
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
        Tree::read(&out).unwrap()
    }

    #[test]
    fn unit_scripts_refuse_only_code_the_project_delivers_at_the_same_path() {
        let root = std::path::PathBuf::from("proj");
        let mut d = Desired { root: root.clone(), ..Default::default() };
        // the project's Door script at the same path; Lib only as a folder (not code); Lamp at another path
        d.insts.insert(key("Workspace.Map.Harbor.Code.Door"), DInst { class: "Script".into(), source: Some("x".into()), file: Some(root.join("src").join("Door.server.luau")), ..Default::default() });
        d.insts.insert(key("Workspace.Map.Harbor.Code.Lib"), DInst { class: "Folder".into(), ..Default::default() });
        d.insts.insert(key("Workspace.Map.Lamp"), DInst { class: "LocalScript".into(), source: Some("x".into()), ..Default::default() });
        let scripts = unit_scripts(&harbor(), &key("Workspace.Map.Harbor"), &d);
        let paths: Vec<String> = scripts.iter().map(|s| s.path.join(".")).collect();
        assert_eq!(paths, ["Workspace.Map.Harbor.Code.Door", "Workspace.Map.Harbor.Code.Lib", "Workspace.Map.Harbor.Dock.Lamp"]);
        let refused = mapped_script_refusals(&scripts);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!((refused[0]["path"].as_str(), refused[0]["file"].as_str(), refused[0]["class"].as_str()), (Some("Workspace.Map.Harbor.Code.Door"), Some("src/Door.server.luau"), Some("Script")));
        assert!(refused[0]["why"].as_str().unwrap().starts_with("code belongs to the project"));
        let w = unmapped_scripts_warning("harbor", &scripts).unwrap();
        assert!(w.starts_with("harbor: 2 script(s)") && w.contains("Workspace.Map.Harbor.Code.Lib [ModuleScript], Workspace.Map.Harbor.Dock.Lamp [LocalScript]"), "{w}");
        assert!(!w.contains("Door"), "{w}");
        // a project that delivers no code there: nothing refused, all three warned about
        let none = unit_scripts(&harbor(), &key("Workspace.Map.Harbor"), &Desired::default());
        assert!(mapped_script_refusals(&none).is_empty());
        assert!(unmapped_scripts_warning("harbor", &none).unwrap().starts_with("harbor: 3 script(s)"));
    }

    #[test]
    fn unmapped_scripts_warning_lists_five_and_counts_the_rest() {
        let s = |i: usize| UnitScript { path: key(&format!("Workspace.U.S{i}")), class: "Script".into(), from: None };
        assert_eq!(unmapped_scripts_warning("u", &[]), None);
        assert_eq!(unmapped_scripts_warning("u", &[UnitScript { from: Some("a.luau".into()), ..s(0) }]), None);
        let w = unmapped_scripts_warning("u", &(0..8).map(s).collect::<Vec<_>>()).unwrap();
        assert!(w.contains("u: 8 script(s)") && w.contains("Workspace.U.S4 [Script] and 3 more") && !w.contains("S5"), "{w}");
    }
}

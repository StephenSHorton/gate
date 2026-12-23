//! `gate world` end to end (design world.md W2/W3, W4a owned units): a real `serve` on
//! 127.0.0.1:0, the CLI as a process, and a fake plugin that keeps its place as an
//! `rbx_dom_weak` tree and serializes units with `rbx_binary` (standing in for
//! `SerializeInstancesAsync`, which also writes references out of the unit as nil). The same
//! fake plays the shared place for `gate land` (record jobs on a `ServerStorage` attribute map).
//! Uses a temporary home and repos, never ~/.gate, never Studio.

use gate::copies::{CopyEntry, Copies};
use gate::runner::Budget;
use gate::server::{serve, Gate, Served};
use gate::studios::{Config, Studios};
use gate::world::value::decode;
use rbx_dom_weak::types::{Attributes, CFrame, Color3, Color3uint8, Enum, Matrix3, Ref, Tags, Variant, Vector3};
use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static N: AtomicU32 = AtomicU32::new(0);

fn temp_home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-world-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    gate::server::canonical(&d).unwrap()
}

/// How much longer than on a quiet PC this test file may wait (`GATE_TIME_SCALE`, default 10
/// here): upper bounds only, so a busy PC makes the tests slower, never failing. Every gate CLI
/// run and the in-process serves get it too (`gate::time_scale`).
fn scale() -> f64 {
    std::env::var("GATE_TIME_SCALE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite()).unwrap_or(10.0).clamp(1.0, 1000.0)
}

/// Appends the test identity and `core.autocrlf` to a fresh repo's `.git/config` (three fewer
/// git runs, each up to 0.5 s on a busy PC).
fn set_test_config(repo: &Path, autocrlf: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).open(repo.join(".git/config")).unwrap();
    write!(f, "[user]\n\tname = test\n\temail = test@localhost\n[core]\n\tautocrlf = {autocrlf}\n").unwrap();
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn git_bytes(dir: &Path, args: &[&str]) -> Vec<u8> {
    let out = std::process::Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}");
    out.stdout
}

/// A worktree whose project has a world folder. `core.autocrlf=true`, the worst case for bytes.
fn worktree(home: &Path, name: &str) -> (PathBuf, PathBuf) {
    let wt = home.join(name);
    std::fs::create_dir_all(wt.join("out")).unwrap();
    git(&wt, &["init", "-q"]);
    set_test_config(&wt, "true");
    let project = wt.join("default.project.json");
    std::fs::write(
        &project,
        r#"{"name":"t","servePlaceIds":[1],"gate":{"world":"world"},"tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}}}}"#,
    )
    .unwrap();
    std::fs::write(wt.join("out/A.luau"), "return 'a'\n").unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "init"]);
    let (top, _) = gate::copies::worktree_of(&wt);
    (top.unwrap(), project)
}

fn register(c: &Copies, id: &str, worktree: Option<&Path>) {
    let file = c.file(id);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"").unwrap();
    let e: CopyEntry = serde_json::from_value(json!({
        "id": id, "file": file, "sourcePlace": 1, "version": 7, "base": "00", "worktree": worktree,
        "commit": null, "created": "2026-12-04T00:00:00Z", "project": null,
    }))
    .unwrap();
    c.update(move |reg| {
        reg.copies.push(e);
        Ok(())
    })
    .unwrap();
}

struct Running {
    base: String,
    port: u16,
    home: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn start(home: &Path, project: &Path) -> Running {
    start_with(home, project, None)
}

/// `start`, committing what the shared place holds to `mirror` (`gate serve --mirror`).
fn start_with(home: &Path, project: &Path, mirror: Option<gate::mirror::Mirror>) -> Running {
    gate::set_time_scale(scale());
    let served = vec![Served { project: project.to_path_buf(), places: vec![1] }];
    let mut g = Gate::new(mirror, served, vec![1], Duration::from_millis(100), false);
    // the copy supervisor (it starts no Studio here: the fake plugins connect by themselves)
    let budget = Budget { min_free_after_launch_mb: 0, launch_estimate_mb: 0, ..Budget::default() };
    let mut cfg = Config::new(budget, Arc::new(|| Ok(64 * 1024)));
    cfg.exe = Some(home.join("no-studio.exe"));
    cfg.desktop = "gate-world-test".into();
    cfg.log_dir = Some(home.join("logs"));
    g.studios = Some(Arc::new(Studios::new(Copies::new(&home.join(".gate")), cfg)));
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let gate = Arc::new(Mutex::new(g));
    let handle = std::thread::spawn(move || serve(server, gate, s2));
    Running { base: format!("http://{addr}"), port: addr.port(), home: home.to_path_buf(), stop, handle: Some(handle) }
}

/// One pooled agent: a fresh connection per request runs Windows out of ports (10048) with
/// several fake plugins polling at once (as in tests/land.rs).
static AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| ureq::AgentBuilder::new().max_idle_connections(256).max_idle_connections_per_host(16).build());

fn post(base: &str, path: &str, body: Value) -> (u16, Value) {
    match AGENT.post(&format!("{base}{path}")).timeout(Duration::from_secs(60).mul_f64(scale())).send_json(body) {
        Ok(resp) => (resp.status(), resp.into_json().unwrap()),
        Err(ureq::Error::Status(code, resp)) => (code, resp.into_json().unwrap()),
        Err(e) => panic!("{e}"),
    }
}

fn get(base: &str, path: &str) -> Value {
    match AGENT.get(&format!("{base}{path}")).call() {
        Ok(resp) => resp.into_json().unwrap(),
        Err(ureq::Error::Status(_, resp)) => resp.into_json().unwrap(),
        Err(e) => panic!("{e}"),
    }
}

/// Begins a copy session with `features` and finishes its first upload; returns the session.
fn connect(r: &Running, copy: &str, features: &[&str]) -> String {
    let b = json!({"protocol": gate::PROTOCOL, "placeId": 0, "placeName": "P", "client": copy, "copy": {"id": copy, "sourcePlace": 1}, "features": features});
    let (code, v) = post(&r.base, "/gate/begin", b);
    assert_eq!(code, 200, "{v}");
    let s = v["session"].as_str().unwrap().to_string();
    let (code, v) = post(&r.base, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
    assert_eq!(code, 200, "{v}");
    s
}

fn cli(r: &Running, cwd: &Path, args: &[&str]) -> (i32, Value, String) {
    cli_env(r, cwd, args, &[])
}

fn cli_env(r: &Running, cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> (i32, Value, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(args)
        .args(["--json", "--port", &r.port.to_string()])
        .current_dir(cwd)
        .env("USERPROFILE", &r.home)
        .env("HOME", &r.home)
        .env("GATE_TIME_SCALE", scale().to_string())
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let v: Value = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(text.trim()).unwrap_or_else(|_| panic!("not one JSON object: {text:?}")) };
    (out.status.code().unwrap(), v, String::from_utf8_lossy(&out.stderr).to_string())
}

// ---------------------------------------------------------------------------------------------
// the fake copy: a place as a WeakDom

type Hook = Box<dyn FnOnce(&mut Place) + Send>;

struct Place {
    dom: WeakDom,
    stamps: BTreeMap<String, String>,
    /// GateIds of instances destroyed by replaces, for re-pointing references to them.
    gone: HashMap<Ref, String>,
    /// As the plugin's `walk.now`: what a land's replace put in an instance's place.
    now: HashMap<Ref, Ref>,
    /// Run once at the next apply job, before its checks: a person editing between gate's read
    /// and its write.
    before_apply: Vec<Hook>,
    /// The plugin dies in the next apply job (after `before_apply`), never reports it, and Studio
    /// comes back with a new session.
    lose_apply: bool,
    /// Run once after the next whole-unit write, before the settled serialization: a person
    /// editing while gate reads the unit back.
    after_write: Vec<Hook>,
    /// Runs once after the next code push: what Studio does with new code (a model rebuilt).
    after_push: Vec<Hook>,
    /// The next finish (after a write) fails, as an upload that errors.
    fail_finish: bool,
    /// A plugin from before `pivot` ops.
    no_pivot: bool,
    /// A plugin from before `order` ops (it knows `pivot`).
    no_order: bool,
    /// A plugin from before `openScripts`: a unit's ops close the editors of the scripts they hit.
    no_open_scripts: bool,
    /// A plugin from before merged terrain voxels (W8): its shared read lists no `terrainMerge`.
    no_terrain_merge: bool,
    /// A plugin from before `removeUnits`: it says each time that it read another instance (as when
    /// Studio's collector made it forget), and fails for a root that isn't the one thing at its path.
    no_remove_units: bool,
    /// As the plugin's `RefWalk.candidate`: the unit a retirement read found safe to remove.
    candidate: Option<Value>,
    /// Units whose uploads arrive as bytes that aren't an rbxm (a reply gate can't read).
    garble: HashSet<String>,
    /// A plugin with feature `stampAfter`: a pull unit marked `stampAfter` isn't stamped, and a
    /// stamp-only apply (every unit carrying `stamp`) stamps what still holds that fingerprint.
    stamp_after: bool,
    /// Models and tables (protocol 11): push ops are applied to the dom, and after every job
    /// the fake reports scripts, gate's folders, model roots and tables as the plugin's sweep
    /// does. Off for the older tests, whose pushes only answer ok.
    report: bool,
    /// The plugin's per-session ids.
    ids: HashMap<Ref, u64>,
    /// Ids the last report sent (the next one sends those gone in `removed`).
    reported: HashSet<u64>,
    /// Each `LocalizationTable`'s entries (`SetEntries`/`GetEntries`).
    entries: HashMap<Ref, Value>,
    /// Studio's rule for a `ProceduralModel`: `(module path, attribute, default)`, an attribute
    /// the module at that path declares. Removed while that module is the model's Generator,
    /// Studio puts it back at the default (a switch doesn't take it away again).
    declares: Vec<(String, String, Variant)>,
    /// Each unit's last `~written` upload in a shared apply.
    written: HashMap<String, Vec<u8>>,
    /// `Workspace.Terrain` (W7): voxels and material slots.
    terrain: FakeTerrain,
    /// Scripts open in a script editor of this Studio, by full path (`FindScriptDocument`): a
    /// `model` replace or `modelDel` whose root or a script inside is open refuses (D29).
    open: HashSet<String>,
    /// Copy-made content (gate world assets): instance -> the property holding an EditableMesh.
    /// The dom holds None there, as Studio serializes it.
    editable: HashMap<Ref, String>,
    /// Every CreateAssetAsync the fake made: `{path, property, creator}`.
    asset_calls: Vec<Value>,
    /// Each assets job's unit specs, as gate sent them.
    asset_jobs: Vec<Value>,
    /// The plugin of copy `.1` dies in the assets job with number `.0` (1 = the first), never
    /// reports it, and Studio comes back with a new session.
    lose_assets_job: Option<(usize, String)>,
    /// Paths in their unit whose upload is refused (no asset id), and whose swap fails after
    /// the upload (an asset id, the content kept).
    fail_uploads: HashSet<String>,
    fail_swaps: HashSet<String>,
}

fn attrs_of(dom: &WeakDom, r: Ref) -> Attributes {
    match dom.get_by_ref(r).and_then(|i| i.properties.get(&ustr("Attributes"))) {
        Some(Variant::Attributes(a)) => a.clone(),
        _ => Attributes::new(),
    }
}

fn attr_str(dom: &WeakDom, r: Ref, name: &str) -> Option<String> {
    match attrs_of(dom, r).get(name)? {
        Variant::String(s) => Some(s.clone()),
        Variant::BinaryString(b) => Some(String::from_utf8_lossy(b.as_ref()).into_owned()),
        _ => None,
    }
}

fn set_attr(dom: &mut WeakDom, r: Ref, name: &str, v: Option<Variant>) {
    let mut a = attrs_of(dom, r);
    match v {
        Some(v) => {
            a.insert(name.to_string(), v);
        }
        None => {
            a.remove(name);
        }
    }
    dom.get_by_ref_mut(r).unwrap().properties.insert(ustr("Attributes"), Variant::Attributes(a));
}

fn tags_of(dom: &WeakDom, r: Ref) -> Vec<String> {
    let mut t: Vec<String> = match dom.get_by_ref(r).and_then(|i| i.properties.get(&ustr("Tags"))) {
        Some(Variant::Tags(t)) => t.iter().map(String::from).collect(),
        _ => vec![],
    };
    t.sort();
    t
}

/// The instance and its descendants, parent first.
fn subtree(dom: &WeakDom, r: Ref) -> Vec<Ref> {
    let mut out = vec![r];
    for c in dom.get_by_ref(r).unwrap().children() {
        out.extend(subtree(dom, *c));
    }
    out
}

/// The plugin's `weldedLoose`: taking `r` out and back could let Studio settle a part (an enabled
/// joint in it, or one anywhere joining a part in it, that holds an unanchored part). Studio's
/// defaults: `Enabled` on, `Anchored` off.
fn welded_loose(dom: &WeakDom, r: Ref) -> bool {
    const PARTS: &[&str] = &["Part", "WedgePart", "CornerWedgePart", "TrussPart", "MeshPart", "UnionOperation", "SpawnLocation", "Seat"];
    const JOINTS: &[&str] = &["Weld", "WeldConstraint", "RigidConstraint", "Motor6D", "ManualWeld", "Snap", "Glue"];
    let loose = |x: &Ref| {
        dom.get_by_ref(*x)
            .is_some_and(|i| PARTS.contains(&i.class.as_str()) && !matches!(i.properties.get(&ustr("Anchored")), Some(Variant::Bool(true))))
    };
    let inside = subtree(dom, r);
    subtree(dom, dom.root_ref()).into_iter().any(|j| {
        let i = dom.get_by_ref(j).unwrap();
        if !JOINTS.contains(&i.class.as_str()) || matches!(i.properties.get(&ustr("Enabled")), Some(Variant::Bool(false))) {
            return false;
        }
        let ends: Vec<Ref> = ["Part0", "Part1", "Attachment0", "Attachment1"]
            .iter()
            .filter_map(|k| match i.properties.get(&ustr(k)) {
                Some(Variant::Ref(t)) if t.is_some() => dom.get_by_ref(*t).map(|e| if e.class.as_str() == "Attachment" { e.parent() } else { *t }),
                _ => None,
            })
            .collect();
        (inside.contains(&j) || ends.iter().any(|e| inside.contains(e))) && ends.iter().any(loose)
    })
}

/// The plugin's `DERIVED` rule: a `GeneratedFolder` right under a `ProceduralModel`.
fn derived_root(dom: &WeakDom, r: Ref) -> bool {
    let i = dom.get_by_ref(r).unwrap();
    i.class.as_str() == "GeneratedFolder" && dom.get_by_ref(i.parent()).is_some_and(|p| p.class.as_str() == "ProceduralModel")
}

/// The plugin's scan: the subtree, parent first, derived subtrees left out.
fn scan(dom: &WeakDom, r: Ref) -> Vec<Ref> {
    if derived_root(dom, r) {
        return vec![];
    }
    let mut out = vec![r];
    for c in dom.get_by_ref(r).unwrap().children() {
        out.extend(scan(dom, *c));
    }
    out
}

/// `r`'s path from the unit's root, the root's name first.
fn path_in_unit(dom: &WeakDom, root: Ref, r: Ref) -> String {
    let above = path_of(dom, dom.get_by_ref(root).unwrap().parent());
    let full = path_of(dom, r);
    if above.is_empty() {
        full
    } else {
        full[above.len() + 1..].to_string()
    }
}

/// The plugin at pull: references from the unit (derived subtrees left out) to outside it.
fn outside_refs(dom: &WeakDom, root: Ref) -> Vec<Value> {
    let inside: HashSet<Ref> = subtree(dom, root).into_iter().collect();
    let mut out = vec![];
    for r in scan(dom, root) {
        if edge_joint(dom, &inside, r) {
            continue; // travels in the joints sidecar
        }
        let mut props: Vec<(String, Ref)> = dom
            .get_by_ref(r)
            .unwrap()
            .properties
            .iter()
            .filter_map(|(k, v)| match v {
                Variant::Ref(t) if t.is_some() && !inside.contains(t) && dom.get_by_ref(*t).is_some() => Some((k.to_string(), *t)),
                _ => None,
            })
            .collect();
        props.sort_by(|a, b| a.0.cmp(&b.0));
        for (k, t) in props {
            let inst = gid_of(dom, r).unwrap_or_else(|| format!("path:{}", path_in_unit(dom, root, r)));
            // as the plugin: a target no dot path names alone isn't recorded
            if resolve_path(dom, &path_of(dom, t)) != Some(t) {
                continue;
            }
            out.push(json!({"instance": inst, "property": k, "target": path_of(dom, t)}));
        }
    }
    out
}

/// The instance a reference names, none when it is empty.
fn ref_of(dom: &WeakDom, r: Ref, prop: &str) -> Ref {
    match dom.get_by_ref(r).unwrap().properties.get(&ustr(prop)) {
        Some(Variant::Ref(t)) => *t,
        _ => Ref::none(),
    }
}

/// As the plugin's `RefWalk.outside`: the path of what a reference names outside the unit at `root`.
fn outside(dom: &WeakDom, root: Ref, t: Ref) -> Option<String> {
    let mut at = dom.get_by_ref(t)?;
    while at.referent() != root {
        match dom.get_by_ref(at.parent()) {
            Some(up) => at = up,
            None => return Some(path_of(dom, t)),
        }
    }
    None
}

/// As the plugin's `RefWalk.before`: (what a checked reference names before the job's first write,
/// whether the plan read it so), by holder and property.
type Before = HashMap<(Ref, String), (Ref, bool)>;

fn refs_before(p: &Place, units: &[Value]) -> Before {
    let mut was = Before::new();
    for u in units {
        let id = u["id"].as_str().unwrap();
        let Some(root) = p.unit_root(id).first().copied() else { continue };
        let ids = by_gid(&p.dom, root);
        for x in u["refs"].as_array().into_iter().flatten().filter(|x| x["check"] == true) {
            let prop = x["property"].as_str().unwrap();
            let Some(&h) = ids.get(x["instance"].as_str().unwrap()) else { continue };
            let cur = ref_of(&p.dom, h, prop);
            // (the plugin tells one the code push took away by its name, which is gone here)
            let gone = cur.is_some() && p.dom.get_by_ref(cur).is_none();
            let same = outside(&p.dom, root, cur).as_deref() == x["expect"].as_str() || (gone && x["expect"].is_string());
            was.insert((h, prop.to_string()), (cur, same));
        }
    }
    was
}

/// The plugin after an insert or replace: points the unit's outside references again; the ones
/// it can't are warnings. A merge's `check` ones are compare-and-swaps against `expect` (none:
/// empty): one that no longer names what it did `before` the job's first write, or what the job's
/// replace put there (`replaced`), is a person's, left and returned as contended. No `target`
/// clears it.
fn point_refs(dom: &mut WeakDom, root: Ref, refs: &Value, only_broken: bool, before: &Before, replaced: &HashMap<Ref, Ref>) -> (Vec<String>, Vec<Value>) {
    let ids = by_gid(dom, root);
    let mut warnings = vec![];
    let mut contended = vec![];
    for x in refs.as_array().into_iter().flatten() {
        let (inst, prop, target) = (x["instance"].as_str().unwrap(), x["property"].as_str().unwrap(), x["target"].as_str());
        let holder = match inst.strip_prefix("path:") {
            Some(rel) => {
                let above = path_of(dom, dom.get_by_ref(root).unwrap().parent());
                resolve_path(dom, &if above.is_empty() { rel.to_string() } else { format!("{above}.{rel}") })
            }
            None => ids.get(inst).copied(),
        };
        let Some(h) = holder else {
            warnings.push(format!("{prop} of {inst}: no such instance in the unit"));
            continue;
        };
        if only_broken {
            // only a reference left pointing at an instance a replace destroyed
            match dom.get_by_ref(h).unwrap().properties.get(&ustr(prop)) {
                Some(Variant::Ref(t)) if t.is_some() && dom.get_by_ref(*t).is_none() => {}
                _ => continue,
            }
        }
        if x["check"] == true {
            let cur = ref_of(dom, h, prop);
            let main = target.map_or(Some(Ref::none()), |t| resolve_path(dom, t));
            let edited = Some(cur) != main
                && match before.get(&(h, prop.to_string())) {
                    Some((was, same)) => !(*same && (cur == *was || replaced.get(was) == Some(&cur))),
                    None => outside(dom, root, cur).as_deref() != x["expect"].as_str(),
                };
            if edited {
                let now = match dom.get_by_ref(cur) {
                    _ if cur.is_none() => "(empty)".into(),
                    None => "(gone)".into(),
                    Some(_) => path_of(dom, cur),
                };
                contended.push(json!({"instance": inst, "property": prop, "path": path_of(dom, h), "ours": target.unwrap_or("(empty)"), "now": now}));
                continue;
            }
        }
        let Some(target) = target else {
            dom.get_by_ref_mut(h).unwrap().properties.insert(ustr(prop), Variant::Ref(Ref::none()));
            continue;
        };
        let Some(t) = resolve_path(dom, target) else {
            warnings.push(format!("{}.{prop}: {target} isn't in the place, so it stays as it is", path_of(dom, h)));
            continue;
        };
        dom.get_by_ref_mut(h).unwrap().properties.insert(ustr(prop), Variant::Ref(t));
    }
    (warnings, contended)
}

/// As the plugin: derived subtrees left out (a generator's clones never stand in for an id).
fn by_gid(dom: &WeakDom, root: Ref) -> HashMap<String, Ref> {
    let mut m = HashMap::new();
    for r in scan(dom, root) {
        if let Some(g) = attr_str(dom, r, "GateId") {
            m.entry(g).or_insert(r);
        }
    }
    m
}

fn gid_of(dom: &WeakDom, r: Ref) -> Option<String> {
    attr_str(dom, r, "GateId")
}

/// As the plugin's `pathProblem`: why no dot path names `r` alone (None: one does).
fn path_problem(dom: &WeakDom, r: Ref) -> Option<String> {
    let mut at = r;
    while at != dom.root_ref() {
        let i = dom.get_by_ref(at).unwrap();
        let same = dom.get_by_ref(i.parent()).unwrap().children().iter().filter(|c| dom.get_by_ref(**c).unwrap().name == i.name).count();
        if same > 1 {
            return Some(format!("{same} instances are at {}", path_of(dom, at)));
        }
        at = i.parent();
    }
    None
}

/// As the plugin's live read: the references and joints out of the unit, and a warning for each
/// one no sidecar can hold (no path names its target alone; a joint between parts without ids).
fn named_ties(dom: &WeakDom, root: Ref) -> (Vec<Value>, Vec<Value>, Vec<String>) {
    let inside: HashSet<Ref> = subtree(dom, root).into_iter().collect();
    let (mut refs, joints, mut warnings) = (outside_refs(dom, root), outside_joints(dom, root), vec![]);
    let mut joined = 0;
    for r in scan(dom, root) {
        if edge_joint(dom, &inside, r) {
            joined += 1;
            continue;
        }
        for (k, v) in &dom.get_by_ref(r).unwrap().properties {
            let Variant::Ref(t) = v else { continue };
            if t.is_none() || inside.contains(t) || dom.get_by_ref(*t).is_none() {
                continue;
            }
            if let Some(why) = path_problem(dom, *t) {
                let id = gid_of(dom, r);
                refs.retain(|x| x["instance"].as_str() != id.as_deref() || x["property"] != k.as_str());
                warnings.push(format!("{}.{k} -> {} isn't recorded: {why} (rename so the path names one instance)", path_of(dom, r), path_of(dom, *t)));
            }
        }
    }
    if joints.len() < joined {
        warnings.push("a joint joins parts across the unit's edge but isn't recorded".into());
    }
    (refs, joints, warnings)
}

fn child_named(dom: &WeakDom, parent: Ref, name: &str) -> Option<Ref> {
    dom.get_by_ref(parent)?.children().iter().copied().find(|c| dom.get_by_ref(*c).unwrap().name == name)
}

fn resolve_path(dom: &WeakDom, path: &str) -> Option<Ref> {
    let mut at = dom.root_ref();
    for name in path.split('.') {
        at = child_named(dom, at, name)?;
    }
    Some(at)
}

fn path_of(dom: &WeakDom, r: Ref) -> String {
    let mut names = vec![];
    let mut at = r;
    while at != dom.root_ref() {
        let i = dom.get_by_ref(at).unwrap();
        names.push(i.name.clone());
        at = i.parent();
    }
    names.reverse();
    names.join(".")
}

/// A `Weld`/`Motor6D` under `root` with a part outside it: `SerializeInstancesAsync` drops the
/// joint whole (design 5.4), so the fake does too.
fn edge_joint(dom: &WeakDom, inside: &HashSet<Ref>, x: Ref) -> bool {
    let i = dom.get_by_ref(x).unwrap();
    matches!(i.class.as_str(), "Weld" | "Motor6D")
        && ["Part0", "Part1"].iter().any(|p| matches!(i.properties.get(&ustr(p)), Some(Variant::Ref(t)) if t.is_some() && !inside.contains(t) && dom.get_by_ref(*t).is_some()))
}

fn serialize(dom: &WeakDom, r: Ref) -> Vec<u8> {
    let inside: HashSet<Ref> = subtree(dom, r).into_iter().collect();
    let mut out = vec![];
    if !inside.iter().any(|x| edge_joint(dom, &inside, *x)) {
        rbx_binary::to_writer(&mut out, dom, &[r]).unwrap();
        return out;
    }
    // copy the subtree without those joints, references inside kept, the rest nil
    let mut copy = WeakDom::new(InstanceBuilder::new("DataModel"));
    let mut map: HashMap<Ref, Ref> = HashMap::new();
    fn walk(dom: &WeakDom, inside: &HashSet<Ref>, x: Ref, copy: &mut WeakDom, parent: Ref, map: &mut HashMap<Ref, Ref>) {
        if edge_joint(dom, inside, x) {
            return;
        }
        let i = dom.get_by_ref(x).unwrap();
        let n = copy.insert(parent, InstanceBuilder::new(i.class).with_name(i.name.clone()).with_properties(i.properties.iter().map(|(k, v)| (*k, v.clone()))));
        map.insert(x, n);
        for c in i.children() {
            walk(dom, inside, *c, copy, n, map);
        }
    }
    let top = copy.root_ref();
    walk(dom, &inside, r, &mut copy, top, &mut map);
    for (_, n) in map.clone() {
        let props: Vec<(rbx_dom_weak::Ustr, Ref)> = copy.get_by_ref(n).unwrap().properties.iter().filter_map(|(k, v)| if let Variant::Ref(t) = v { Some((*k, *t)) } else { None }).collect();
        for (k, t) in props {
            let to = map.get(&t).copied().unwrap_or(Ref::none());
            copy.get_by_ref_mut(n).unwrap().properties.insert(k, Variant::Ref(to));
        }
    }
    rbx_binary::to_writer(&mut out, &copy, &[map[&r]]).unwrap();
    out
}

fn cf_json(c: &CFrame) -> Value {
    let o = &c.orientation;
    let v: Vec<String> = [c.position.x, c.position.y, c.position.z, o.x.x, o.x.y, o.x.z, o.y.x, o.y.y, o.y.z, o.z.x, o.z.y, o.z.z].iter().map(|x| format!("{:e}", *x as f64)).collect();
    json!({"t": "CF", "v": v})
}

/// The plugin at pull: the unit's joints to outside it.
fn outside_joints(dom: &WeakDom, root: Ref) -> Vec<Value> {
    let inside: HashSet<Ref> = subtree(dom, root).into_iter().collect();
    let mut out = vec![];
    for x in scan(dom, root) {
        if !edge_joint(dom, &inside, x) {
            continue;
        }
        let i = dom.get_by_ref(x).unwrap();
        let part = |p: &str| match i.properties.get(&ustr(p)) {
            Some(Variant::Ref(t)) if t.is_none() => Some(String::new()),
            Some(Variant::Ref(t)) if inside.contains(t) => gid_of(dom, *t).map(|g| format!("gid:{g}")),
            Some(Variant::Ref(t)) => Some(path_of(dom, *t)),
            _ => Some(String::new()),
        };
        // (as the plugin: one between instances without ids isn't recorded)
        let (Some(parent), Some(part0), Some(part1)) = (gid_of(dom, i.parent()), part("Part0"), part("Part1")) else { continue };
        let cf = |p: &str| match i.properties.get(&ustr(p)) {
            Some(Variant::CFrame(c)) => cf_json(c),
            _ => cf_json(&CFrame::new(Vector3::new(0.0, 0.0, 0.0), Matrix3::identity())),
        };
        out.push(json!({"class": i.class.as_str(), "name": i.name, "parent": parent, "part0": part0, "part1": part1, "c0": cf("C0"), "c1": cf("C1"), "enabled": true}));
    }
    out
}

/// The plugin after a write: recorded joints whose parent lacks them are made again.
fn restore_joints(dom: &mut WeakDom, root: Ref, joints: &Value) -> Vec<String> {
    let ids = by_gid(dom, root);
    let mut warnings = vec![];
    for j in joints.as_array().into_iter().flatten() {
        let Some(&parent) = ids.get(j["parent"].as_str().unwrap()) else {
            warnings.push(format!("joint {}: its parent isn't in the unit", j["name"]));
            continue;
        };
        let (name, class) = (j["name"].as_str().unwrap(), j["class"].as_str().unwrap());
        if dom.get_by_ref(parent).unwrap().children().iter().any(|c| dom.get_by_ref(*c).map(|i| i.name == name && i.class.as_str() == class).unwrap_or(false)) {
            continue;
        }
        let part = |x: &str| -> Option<Ref> {
            if x.is_empty() {
                Some(Ref::none())
            } else if let Some(g) = x.strip_prefix("gid:") {
                ids.get(g).copied()
            } else {
                resolve_path(dom, x)
            }
        };
        let parts = [j["part0"].as_str().unwrap(), j["part1"].as_str().unwrap()];
        let (Some(p0), Some(p1)) = (part(parts[0]), part(parts[1])) else {
            let gone = parts[usize::from(part(parts[0]).is_some())];
            warnings.push(format!("{}.{name}: {gone} isn't in the place, so the joint wasn't made", path_of(dom, parent)));
            continue;
        };
        let none = |_: &str| None;
        let c0 = decode(&j["c0"], None, &none).unwrap();
        let c1 = decode(&j["c1"], None, &none).unwrap();
        dom.insert(parent, InstanceBuilder::new(class).with_name(name).with_property("Part0", p0).with_property("Part1", p1).with_property("C0", c0).with_property("C1", c1));
    }
    warnings
}

/// The plugin's inbound scan: references from outside `root` into the instances `gids` (and
/// below them).
fn inbound_refs(dom: &WeakDom, root: Ref, gids: &[Value]) -> Vec<Value> {
    let ids = by_gid(dom, root);
    let mut targets: HashMap<Ref, String> = HashMap::new();
    for g in gids.iter().filter_map(Value::as_str) {
        if let Some(&r) = ids.get(g) {
            for d in subtree(dom, r) {
                targets.entry(d).or_insert_with(|| g.to_string());
            }
        }
    }
    let inside: HashSet<Ref> = subtree(dom, root).into_iter().collect();
    let mut out = vec![];
    for d in subtree(dom, dom.root_ref()) {
        if inside.contains(&d) {
            continue;
        }
        for (k, v) in &dom.get_by_ref(d).unwrap().properties {
            if let Variant::Ref(t) = v {
                if let Some(g) = targets.get(t) {
                    out.push(json!({"holder": path_of(dom, d), "property": k.as_str(), "target": g, "targetPath": path_of(dom, *t)}));
                }
            }
        }
    }
    out
}

fn fingerprint(b: &[u8]) -> String {
    gate::world::rbxm::sha256_hex(b)
}

/// Some ancestor of `r` (not `r`) carries `GateModel`: inside a delivered model.
fn inside_model(dom: &WeakDom, r: Ref) -> bool {
    let mut at = dom.get_by_ref(r).unwrap().parent();
    while let Some(i) = dom.get_by_ref(at) {
        if attr_str(dom, at, "GateModel").is_some() {
            return true;
        }
        at = i.parent();
    }
    false
}

/// The plugin's canonical entries (design 4.7): each `[Key, Source, Context, Example, [[locale,
/// text]...]]` with non-empty texts sorted by locale, entries sorted by Key, Context, Source,
/// Example, as JSON.
type Entry = (String, String, String, String, Vec<(String, String)>);

fn canonical_entries(entries: &Value) -> String {
    let mut list: Vec<Entry> = entries
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            let f = |k: &str| e[k].as_str().unwrap_or("").to_string();
            let mut values: Vec<(String, String)> = e["Values"].as_object().into_iter().flatten().filter_map(|(l, t)| t.as_str().filter(|t| !t.is_empty()).map(|t| (l.clone(), t.to_string()))).collect();
            values.sort();
            (f("Key"), f("Source"), f("Context"), f("Example"), values)
        })
        .collect();
    list.sort_by(|a, b| (&a.0, &a.2, &a.1, &a.3).cmp(&(&b.0, &b.2, &b.1, &b.3)));
    let arr: Vec<Value> = list.into_iter().map(|(k, s, c, x, v)| json!([k, s, c, x, v.into_iter().map(|(l, t)| json!([l, t])).collect::<Vec<_>>()])).collect();
    serde_json::to_string(&arr).unwrap()
}

fn canonical_fp(entries: &Value) -> String {
    fingerprint(canonical_entries(entries).as_bytes())
}

/// The push job's model file, raw.
fn download_raw(base: &str, session: &str, job: u64, unit: &str) -> Vec<u8> {
    let resp = AGENT.get(&format!("{base}/gate/world/blob?session={session}&job={job}&unit={unit}")).call().unwrap();
    let mut b = vec![];
    resp.into_reader().read_to_end(&mut b).unwrap();
    b
}

/// Uploads in two parts and returns serve's answer to the last.
fn upload_answer(base: &str, session: &str, job: u64, unit: &str, bytes: &[u8]) -> Value {
    let mid = bytes.len() / 2;
    let mut last = Value::Null;
    for (k, part) in [&bytes[..mid], &bytes[mid..]].iter().enumerate() {
        let url = format!("{base}/gate/world/blob?session={session}&job={job}&unit={unit}&part={k}&parts=2");
        last = AGENT.post(&url).send_bytes(part).unwrap().into_json().unwrap();
    }
    last
}

/// A push's read of live models (`models: true`), as the plugin answers it.
fn model_read_job(base: &str, session: &str, job: u64, w: &Value, place: &Mutex<Place>) -> Vec<Value> {
    let p = place.lock().unwrap();
    let mut out = vec![];
    for u in w["units"].as_array().unwrap() {
        let unit = u["id"].as_str().unwrap();
        let path = u["modelPath"].as_array().unwrap();
        let Some(r) = p.resolve_names(path, true) else {
            out.push(json!({"unit": unit, "found": false}));
            continue;
        };
        let bytes = serialize(&p.dom, r);
        upload(base, session, job, unit, &bytes);
        let i = p.dom.get_by_ref(r).unwrap();
        out.push(json!({"unit": unit, "found": true, "path": path_of(&p.dom, r), "class": i.class.as_str(), "stamp": attr_str(&p.dom, r, "GateModel"), "fp": fingerprint(&bytes), "blob": true}));
    }
    out
}

/// As the plugin's `Assets.listed(Assets.find(root))`: the copy-made content under `root`.
fn copy_made(p: &Place, root: Ref) -> Vec<Value> {
    let one = |x: Ref, prop: &String| {
        let mut v = json!({"path": path_in_unit(&p.dom, root, x), "class": p.dom.get_by_ref(x).unwrap().class.as_str(), "property": prop, "kind": "Object"});
        if let Some(gid) = gid_of(&p.dom, x) {
            v["gid"] = json!(gid);
        }
        v
    };
    subtree(&p.dom, root).into_iter().filter_map(|x| p.editable.get(&x).map(|prop| one(x, prop))).collect()
}

/// A `gate view --copy` read (feature `copyRead`), as the plugin answers it: the subtree's
/// serialization uploaded as the unit, nothing written; refused outside an agent's copy.
fn copy_read_job(base: &str, session: &str, job: u64, w: &Value, place: &Mutex<Place>, real_place: bool) -> Vec<Value> {
    let p = place.lock().unwrap();
    let mut out = vec![];
    for u in w["units"].as_array().unwrap() {
        let unit = u["id"].as_str().unwrap();
        if real_place || w["shared"] == true || w["kind"] != "read" {
            out.push(json!({"unit": unit, "error": "gate view --copy reads only an agent's own copy, never a test place or the shared place"}));
            continue;
        }
        let Some(r) = resolve_path(&p.dom, u["path"].as_str().unwrap()) else {
            out.push(json!({"unit": unit, "found": false}));
            continue;
        };
        let bytes = serialize(&p.dom, r);
        upload(base, session, job, unit, &bytes);
        let i = p.dom.get_by_ref(r).unwrap();
        let mut v = json!({"unit": unit, "found": true, "path": path_of(&p.dom, r), "class": i.class.as_str(), "instances": subtree(&p.dom, r).len(), "bytes": bytes.len(), "blob": true});
        let made = copy_made(&p, r);
        if !made.is_empty() {
            v["unuploaded"] = json!(made);
        }
        out.push(v);
    }
    out
}

/// After every job, as the plugin's sweep: what the place holds now (reporting places only).
fn post_report(base: &str, session: &str, place: &Mutex<Place>) {
    let mut p = place.lock().unwrap();
    if !p.report {
        return;
    }
    let mut m = p.report_msg();
    drop(p);
    m["session"] = json!(session);
    let (code, v) = post(base, "/gate/scripts", m);
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["errors"], json!([]), "{v}");
}

/// Copies `src` (from `from`) and its subtree under `parent`, references kept as they are (so
/// they point into `from` until re-pointed).
fn copy_in(from: &WeakDom, src: Ref, dom: &mut WeakDom, parent: Ref) -> Ref {
    let i = from.get_by_ref(src).unwrap();
    let b = InstanceBuilder::new(i.class).with_name(i.name.clone()).with_properties(i.properties.iter().map(|(k, v)| (*k, v.clone())));
    let new = dom.insert(parent, b);
    for c in i.children().to_vec() {
        copy_in(from, c, dom, new);
    }
    new
}

impl Place {
    /// A place with Workspace and ServerStorage (as folders: only their names matter here).
    fn new() -> Place {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        dom.insert(root, InstanceBuilder::new("Folder").with_name("Workspace"));
        dom.insert(root, InstanceBuilder::new("Folder").with_name("ServerStorage"));
        Place {
            dom,
            stamps: BTreeMap::new(),
            gone: HashMap::new(),
            now: HashMap::new(),
            before_apply: vec![],
            lose_apply: false,
            after_write: vec![],
            after_push: vec![],
            fail_finish: false,
            no_pivot: false,
            no_order: false,
            no_open_scripts: false,
            no_terrain_merge: false,
            no_remove_units: false,
            candidate: None,
            garble: HashSet::new(),
            stamp_after: false,
            report: false,
            ids: HashMap::new(),
            reported: HashSet::new(),
            entries: HashMap::new(),
            declares: vec![],
            written: HashMap::new(),
            terrain: FakeTerrain::default(),
            open: HashSet::new(),
            editable: HashMap::new(),
            asset_calls: vec![],
            asset_jobs: vec![],
            lose_assets_job: None,
            fail_uploads: HashSet::new(),
            fail_swaps: HashSet::new(),
        }
    }

    /// The plugin's `Models.openInside`: the first script at or under `root` open in an editor.
    fn open_inside(&self, root: Ref) -> Option<String> {
        let script = |r: Ref| matches!(self.dom.get_by_ref(r).unwrap().class.as_str(), "Script" | "LocalScript" | "ModuleScript");
        let found = subtree(&self.dom, root).into_iter().find(|r| script(*r) && self.open.contains(&path_of(&self.dom, *r)))?;
        Some(format!("{} is open in an editor in Studio; close it there, then push again", path_of(&self.dom, found)))
    }

    /// The plugin's `Models.openFor` (but for scripts a move takes out of what goes).
    fn open_for(&self, root: Ref, ops: &Value) -> Option<String> {
        let live = by_gid(&self.dom, root);
        ops.as_array()?.iter().find_map(|o| {
            let at = *live.get(o["gid"].as_str()?)?;
            let closes = o["op"] == "delete" || (o["op"] == "replace" && self.open.contains(&path_of(&self.dom, at)));
            let why = if closes { self.open_inside(at) } else { None };
            why.map(|w| w.replace(", then push again", ""))
        })
    }

    /// The default Studio puts back for attribute `name` of `inst`, removed now (see `declares`).
    fn put_back(&self, inst: Ref, name: &str) -> Option<Variant> {
        let i = self.dom.get_by_ref(inst)?;
        if i.class.as_str() != "ProceduralModel" {
            return None;
        }
        let Some(Variant::Ref(g)) = i.properties.get(&ustr("Generator")) else { return None };
        self.dom.get_by_ref(*g)?;
        let module = path_of(&self.dom, *g);
        self.declares.iter().find(|(m, a, _)| *m == module && a == name).map(|(_, _, v)| v.clone())
    }

    /// A place that applies push ops and reports (models and tables), with ReplicatedStorage.
    fn reporting() -> Place {
        let mut p = Place::new();
        let root = p.dom.root_ref();
        p.dom.insert(root, InstanceBuilder::new("Folder").with_name("ReplicatedStorage"));
        p.report = true;
        p
    }

    fn id_of(&mut self, r: Ref) -> u64 {
        let next = self.ids.len() as u64 + 100;
        *self.ids.entry(r).or_insert(next)
    }

    /// From the service down to `r`, as the plugin's links.
    fn chain(&mut self, r: Ref) -> Vec<Value> {
        let mut refs = vec![];
        let mut at = r;
        while at != self.dom.root_ref() {
            refs.push(at);
            at = self.dom.get_by_ref(at).unwrap().parent();
        }
        refs.reverse();
        refs.into_iter()
            .map(|x| {
                let id = self.id_of(x);
                let i = self.dom.get_by_ref(x).unwrap();
                json!({"id": id, "name": i.name, "class": i.class.as_str()})
            })
            .collect()
    }

    /// What the plugin's sweep sends: scripts outside models, gate's folders, model roots (never
    /// what is inside one) and tables carrying `GateTable`, and the ids gone since.
    fn report_msg(&mut self) -> Value {
        let (mut scripts, mut folders) = (vec![], vec![]);
        let all = subtree(&self.dom, self.dom.root_ref());
        for r in all.into_iter().skip(1) {
            if inside_model(&self.dom, r) || self.dom.get_by_ref(r).unwrap().parent() == self.dom.root_ref() {
                continue;
            }
            let class = self.dom.get_by_ref(r).unwrap().class.to_string();
            let model = attr_str(&self.dom, r, "GateModel");
            let table = attr_str(&self.dom, r, "GateTable");
            let gate = attrs_of(&self.dom, r).get("GateFolder").is_some();
            if model.is_none() && ["Script", "LocalScript", "ModuleScript"].contains(&class.as_str()) {
                let source = match self.dom.get_by_ref(r).unwrap().properties.get(&ustr("Source")) {
                    Some(Variant::String(s)) => s.clone(),
                    _ => String::new(),
                };
                let mut m = json!({"id": self.id_of(r), "chain": self.chain(r), "source": source});
                if let Some(h) = attr_str(&self.dom, r, "GateHash") {
                    m["stamp"] = json!(h);
                }
                if let Some(l) = attr_str(&self.dom, r, "GateLand") {
                    m["land"] = json!(l);
                }
                scripts.push(m);
            } else if gate || model.is_some() || table.is_some() {
                let mut m = json!({"id": self.id_of(r), "chain": self.chain(r), "gate": gate, "foreign": false, "extras": false});
                if let Some(raw) = model {
                    m["model"] = json!(raw);
                }
                if let (Some(raw), "LocalizationTable") = (table, class.as_str()) {
                    let live = canonical_fp(self.entries.get(&r).unwrap_or(&json!([])));
                    let edited = gate::models::parse_stamp(&raw).is_none_or(|st| st.fp != live);
                    m["table"] = json!({"stamp": raw, "edited": edited});
                }
                folders.push(m);
            }
        }
        let now: HashSet<u64> = scripts.iter().chain(folders.iter()).map(|m| m["id"].as_u64().unwrap()).collect();
        let removed: Vec<u64> = self.reported.difference(&now).copied().collect();
        self.reported = now;
        json!({"scripts": scripts, "folders": folders, "removed": removed})
    }

    /// The instance at `path` (names from the service down); at the last step a sibling
    /// carrying `GateModel` wins when `model`.
    fn resolve_names(&self, path: &[Value], model: bool) -> Option<Ref> {
        let mut at = self.dom.root_ref();
        for (k, n) in path.iter().enumerate() {
            let n = n.as_str()?;
            let kids: Vec<Ref> = self.dom.get_by_ref(at)?.children().iter().copied().filter(|c| self.dom.get_by_ref(*c).unwrap().name == n).collect();
            let last = k + 1 == path.len();
            at = match (last && model).then(|| kids.iter().copied().find(|c| attr_str(&self.dom, *c, "GateModel").is_some())).flatten() {
                Some(m) => m,
                None => *kids.first()?,
            };
        }
        Some(at)
    }

    /// A push's ops as the plugin applies them (the ones these tests use).
    fn apply_push(&mut self, base: &str, session: &str, job: u64, ops: &[Value]) -> Vec<Value> {
        ops.iter().map(|op| self.push_op(base, session, job, op)).collect()
    }

    fn push_op(&mut self, base: &str, session: &str, job: u64, op: &Value) -> Value {
        let path = op["path"].as_array().unwrap();
        let dotted = path.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(".");
        let last = path.last().and_then(Value::as_str).unwrap_or("").to_string();
        let parent = self.resolve_names(&path[..path.len() - 1], false);
        let fail = |why: String| json!({"ok": false, "reason": why});
        match op["op"].as_str().unwrap() {
            "dir" => {
                let Some(parent) = parent else { return fail(format!("missing {dotted}")) };
                if let Some(r) = child_named(&self.dom, parent, &last) {
                    if self.dom.get_by_ref(r).unwrap().class == "Folder" {
                        set_attr(&mut self.dom, r, "GateFolder", Some(Variant::Bool(true)));
                    }
                    return json!({"ok": true, "existed": true});
                }
                let r = self.dom.insert(parent, InstanceBuilder::new(op["class"].as_str().unwrap()).with_name(last));
                set_attr(&mut self.dom, r, "GateFolder", Some(Variant::Bool(true)));
                json!({"ok": true})
            }
            "rmdir" => {
                let Some(r) = self.resolve_names(path, false) else { return json!({"ok": true}) };
                if let Some(raw) = attr_str(&self.dom, r, "GateTable") {
                    let live = canonical_fp(self.entries.get(&r).unwrap_or(&json!([])));
                    if gate::models::parse_stamp(&raw).is_none_or(|st| st.fp != live) {
                        return fail("entries edited in Studio since gate looked".into());
                    }
                }
                if !self.dom.get_by_ref(r).unwrap().children().is_empty() {
                    return fail("not empty".into());
                }
                self.dom.destroy(r);
                self.entries.remove(&r);
                json!({"ok": true})
            }
            "del" => {
                let Some(r) = self.resolve_names(path, false) else { return json!({"ok": true}) };
                match self.dom.get_by_ref(r).unwrap().properties.get(&ustr("Source")) {
                    Some(Variant::String(s)) if op["expect"] == s.as_str() => {}
                    _ => return fail("changed in Studio".into()),
                }
                self.dom.destroy(r);
                json!({"ok": true})
            }
            "put" => {
                let Some(parent) = parent else { return fail(format!("missing {dotted}")) };
                let source = op["source"].as_str().unwrap();
                let r = match (child_named(&self.dom, parent, &last), op["expect"].as_str()) {
                    (Some(_), None) => return fail("already exists".into()),
                    (None, Some(_)) => return fail("gone".into()),
                    (None, None) => self.dom.insert(parent, InstanceBuilder::new(op["class"].as_str().unwrap()).with_name(last)),
                    (Some(r), Some(expect)) => {
                        let now = match self.dom.get_by_ref(r).unwrap().properties.get(&ustr("Source")) {
                            Some(Variant::String(s)) => s.clone(),
                            _ => String::new(),
                        };
                        if now != expect {
                            return fail("changed in Studio".into());
                        }
                        r
                    }
                };
                self.dom.get_by_ref_mut(r).unwrap().properties.insert(ustr("Source"), Variant::String(source.into()));
                set_attr(&mut self.dom, r, "GateHash", Some(Variant::String(op["stamp"].as_str().unwrap().into())));
                if let Some(l) = op["land"].as_str() {
                    set_attr(&mut self.dom, r, "GateLand", Some(Variant::String(l.into())));
                }
                json!({"ok": true})
            }
            "model" => {
                let Some(parent) = parent else { return fail(format!("missing {dotted}")) };
                let key = op["key"].as_str().unwrap();
                let blob = op["blob"].as_str().unwrap();
                let bytes = download_raw(base, session, job, key);
                let file = if bytes.starts_with(b"<roblox!") { rbx_binary::from_reader(&bytes[..]).unwrap() } else { rbx_xml::from_reader_default(&bytes[..]).unwrap() };
                let tops = file.root().children().to_vec();
                if tops.len() != 1 {
                    return fail(format!("the file holds {} root instances, not one", tops.len()));
                }
                // compare-and-swap with what gate read
                let old = match op["expect"].get("fp").and_then(Value::as_str) {
                    None => {
                        if child_named(&self.dom, parent, &last).is_some() {
                            return fail(format!("something is already at {dotted} in Studio (gate didn't put it there); push again"));
                        }
                        None
                    }
                    Some(fp) => {
                        let old = self.resolve_names(path, true);
                        let ok = old.is_some_and(|o| (attr_str(&self.dom, o, "GateModel").is_some() || op["adopt"] == true) && fingerprint(&serialize(&self.dom, o)) == fp);
                        if !ok {
                            return fail("changed in Studio since gate read it; push again".into());
                        }
                        if let Some(why) = old.and_then(|o| self.open_inside(o)) {
                            return fail(why);
                        }
                        old
                    }
                };
                let new = copy_in(&file, tops[0], &mut self.dom, parent);
                self.dom.get_by_ref_mut(new).unwrap().name = last.clone();
                set_attr(&mut self.dom, new, "GateModel", Some(Variant::String(gate::models::stamp_text(blob, ""))));
                if let Some(o) = old {
                    self.dom.destroy(o);
                }
                let answer = upload_answer(base, session, job, &format!("{key}~written"), &serialize(&self.dom, new));
                match answer["fp"].as_str() {
                    Some(fp) => {
                        set_attr(&mut self.dom, new, "GateModel", Some(Variant::String(gate::models::stamp_text(blob, fp))));
                        json!({"ok": true, "fp": fp})
                    }
                    None => json!({"ok": true, "warning": format!("written, but not fingerprinted ({}): the next change to it is refused until --force", answer["fpError"])}),
                }
            }
            "modelDel" => {
                let Some(r) = self.resolve_names(path, true) else { return json!({"ok": true}) };
                let st = attr_str(&self.dom, r, "GateModel").and_then(|raw| gate::models::parse_stamp(&raw));
                if st.is_none_or(|st| st.blob != op["blob"].as_str().unwrap()) {
                    return fail("changed in Studio since gate looked".into());
                }
                if Some(fingerprint(&serialize(&self.dom, r)).as_str()) != op["expect"]["fp"].as_str() {
                    return fail("edited in Studio since gate read it; left in place".into());
                }
                if let Some(why) = self.open_inside(r) {
                    return fail(why);
                }
                self.dom.destroy(r);
                json!({"ok": true})
            }
            "table" => {
                let Some(r) = self.resolve_names(path, false) else { return fail(format!("missing {dotted}")) };
                let class = self.dom.get_by_ref(r).unwrap().class.to_string();
                if class != "LocalizationTable" {
                    return fail(format!("is a {class} in Studio, not a LocalizationTable"));
                }
                let now = self.entries.get(&r).cloned().unwrap_or(json!([]));
                let expect = &op["expect"];
                if let Some(fp) = expect["fp"].as_str() {
                    if canonical_fp(&now) != fp {
                        return fail("entries edited in Studio since gate looked".into());
                    }
                } else if expect["t"] == "new" {
                    let empty = now.as_array().is_none_or(|a| a.is_empty());
                    if !empty && canonical_fp(&now) != canonical_fp(&op["entries"]) && op["adopt"] != true {
                        return fail("already has entries gate didn't set (gate push --adopt replaces them)".into());
                    }
                }
                self.entries.insert(r, op["entries"].clone());
                let fp = canonical_fp(&op["entries"]);
                set_attr(&mut self.dom, r, "GateTable", Some(Variant::String(gate::models::stamp_text(op["blob"].as_str().unwrap(), &fp))));
                json!({"ok": true})
            }
            _ => json!({"ok": true}),
        }
    }

    fn unit_root(&self, id: &str) -> Vec<Ref> {
        subtree(&self.dom, self.dom.root_ref()).into_iter().filter(|r| attr_str(&self.dom, *r, "GateUnit").as_deref() == Some(id) && tags_of(&self.dom, *r).iter().any(|t| t == "GateUnit")).collect()
    }

    fn unit_bytes(&self, id: &str) -> Vec<u8> {
        serialize(&self.dom, self.unit_root(id)[0])
    }

    /// A ref inside `root` by its path below the root (`Base.Weld`).
    fn at(&self, path: &str) -> Ref {
        resolve_path(&self.dom, path).unwrap_or_else(|| panic!("no {path}"))
    }

    fn set(&mut self, path: &str, prop: &str, v: Variant) {
        let r = self.at(path);
        self.dom.get_by_ref_mut(r).unwrap().properties.insert(ustr(prop), v);
    }

    /// References that point outside the dom (into a file's tree, or at a replaced instance)
    /// go to the instance with the same GateId; without one they stay as they are, as in Studio.
    fn repoint(&mut self, root: Ref, file: Option<&WeakDom>) {
        let live = by_gid(&self.dom, root);
        for r in subtree(&self.dom, root) {
            let props: Vec<(rbx_dom_weak::Ustr, Ref)> = self
                .dom
                .get_by_ref(r)
                .unwrap()
                .properties
                .iter()
                .filter_map(|(k, v)| match v {
                    Variant::Ref(t) if t.is_some() && self.dom.get_by_ref(*t).is_none() => Some((*k, *t)),
                    _ => None,
                })
                .collect();
            for (k, t) in props {
                let g = self.gone.get(&t).cloned().or_else(|| file.and_then(|f| f.get_by_ref(t).and_then(|_| gid_of(f, t))));
                let Some(to) = g.and_then(|g| live.get(&g).copied()) else { continue };
                self.dom.get_by_ref_mut(r).unwrap().properties.insert(k, Variant::Ref(to));
            }
        }
    }

    fn apply_ops(&mut self, root: Ref, ops: &[Value], file: Option<&WeakDom>, shared: bool) -> Vec<Value> {
        let file_ids = file.map(|f| by_gid(f, f.get_by_ref(f.root_ref()).unwrap().children()[0])).unwrap_or_default();
        let mut results = vec![];
        for op in ops {
            let live = by_gid(&self.dom, root);
            let resolve = |g: &str| live.get(g).copied();
            let gid = op["gid"].as_str().unwrap_or("");
            let inst = live.get(gid).copied();
            // an op done by leaving things as they are on purpose (as the plugin's `skipped`)
            let mut skipped: Option<&str> = None;
            let res: Result<(), String> = (|| {
                match op["op"].as_str().unwrap() {
                    "pair" => {
                        if inst.is_some() {
                            return Err("already in the unit".into());
                        }
                        let parent = resolve(op["parent"].as_str().unwrap()).ok_or("no parent")?;
                        let found: Vec<Ref> = self
                            .dom
                            .get_by_ref(parent)
                            .unwrap()
                            .children()
                            .iter()
                            .copied()
                            .filter(|c| {
                                let i = self.dom.get_by_ref(*c).unwrap();
                                i.name == op["name"].as_str().unwrap() && i.class.as_str() == op["class"].as_str().unwrap() && gid_of(&self.dom, *c).is_none()
                            })
                            .collect();
                        if found.len() != 1 {
                            return Err(format!("{} instances without a GateId there now", found.len()));
                        }
                        set_attr(&mut self.dom, found[0], "GateId", Some(Variant::String(gid.into())));
                    }
                    "insert" => {
                        let (f, src) = (file.unwrap(), file_ids[gid]);
                        let parent = resolve(op["parent"].as_str().unwrap()).ok_or("no parent")?;
                        copy_in(f, src, &mut self.dom, parent);
                    }
                    "move" => {
                        let inst = inst.ok_or("missing")?;
                        let p = self.dom.get_by_ref(inst).unwrap().parent();
                        if gid_of(&self.dom, p).as_deref() != op["expect"].as_str() {
                            return Err("moved meanwhile".into());
                        }
                        self.dom.transfer_within(inst, resolve(op["parent"].as_str().unwrap()).ok_or("no parent")?);
                    }
                    "replace" => {
                        let inst = inst.ok_or("missing")?;
                        let f = file.unwrap();
                        let parent = self.dom.get_by_ref(inst).unwrap().parent();
                        let i = f.get_by_ref(file_ids[gid]).unwrap();
                        let b = InstanceBuilder::new(i.class).with_name(i.name.clone()).with_properties(i.properties.iter().map(|(k, v)| (*k, v.clone())));
                        let new = self.dom.insert(parent, b);
                        for c in self.dom.get_by_ref(inst).unwrap().children().to_vec() {
                            self.dom.transfer_within(c, new);
                        }
                        if shared {
                            // as the plugin: references from outside the unit follow the instance
                            let inside: HashSet<Ref> = subtree(&self.dom, root).into_iter().collect();
                            for d in subtree(&self.dom, self.dom.root_ref()) {
                                if inside.contains(&d) {
                                    continue;
                                }
                                let hits: Vec<rbx_dom_weak::Ustr> = self.dom.get_by_ref(d).unwrap().properties.iter().filter(|(_, v)| **v == Variant::Ref(inst)).map(|(k, _)| *k).collect();
                                for k in hits {
                                    self.dom.get_by_ref_mut(d).unwrap().properties.insert(k, Variant::Ref(new));
                                }
                            }
                            self.now.insert(inst, new);
                        }
                        self.gone.insert(inst, gid.to_string());
                        self.dom.destroy(inst);
                    }
                    // a model's WorldPivot serializes as WorldPivotData; `pivot` moves what a
                    // ProceduralModel generated too
                    kind @ ("set" | "pivot") if op["prop"] == "WorldPivot" => {
                        let inst = inst.ok_or("missing")?;
                        if kind == "pivot" && self.no_pivot {
                            return Err("unknown op pivot".into());
                        }
                        let old = match self.dom.get_by_ref(inst).unwrap().properties.get(&ustr("WorldPivotData")) {
                            Some(Variant::OptionalCFrame(Some(c))) => Some(*c),
                            _ => None,
                        };
                        if op["expect"]["t"] != "any" && decode(&op["expect"], None, &resolve) != old.map(Variant::CFrame) {
                            return Err("WorldPivot changed meanwhile".into());
                        }
                        let Some(Variant::CFrame(to)) = decode(&op["value"], None, &resolve) else { return Err("can't decode".into()) };
                        self.dom.get_by_ref_mut(inst).unwrap().properties.insert(ustr("WorldPivotData"), Variant::OptionalCFrame(Some(to)));
                        if kind == "pivot" {
                            // (no rotation here)
                            let (a, b) = (old.unwrap().position, to.position);
                            shift_generated(&mut self.dom, inst, Vector3::new(b.x - a.x, b.y - a.y, b.z - a.z));
                        }
                    }
                    "set" => {
                        let inst = inst.ok_or("missing")?;
                        let prop = op["prop"].as_str().unwrap();
                        let cur = if prop == "Name" { Some(Variant::String(self.dom.get_by_ref(inst).unwrap().name.clone())) } else { self.dom.get_by_ref(inst).unwrap().properties.get(&ustr(prop)).cloned() };
                        if op["expect"]["t"] != "any" && decode(&op["expect"], cur.as_ref(), &resolve) != cur {
                            return Err(format!("{prop} changed meanwhile"));
                        }
                        let v = decode(&op["value"], cur.as_ref(), &resolve).ok_or("can't decode")?;
                        match (prop, v) {
                            ("Name", Variant::String(s)) => self.dom.get_by_ref_mut(inst).unwrap().name = s,
                            (_, v) => {
                                self.dom.get_by_ref_mut(inst).unwrap().properties.insert(ustr(prop), v);
                            }
                        }
                    }
                    "attr" => {
                        let inst = inst.ok_or("missing")?;
                        let name = op["name"].as_str().unwrap();
                        let cur = attrs_of(&self.dom, inst).get(name).cloned();
                        let want = if op["expect"].is_null() { None } else { decode(&op["expect"], cur.as_ref(), &resolve) };
                        if want != cur {
                            return Err("attribute changed meanwhile".into());
                        }
                        let v = if op["value"].is_null() { None } else { decode(&op["value"], cur.as_ref(), &resolve) };
                        let v = if v.is_none() { self.put_back(inst, name) } else { v };
                        set_attr(&mut self.dom, inst, name, v);
                    }
                    "tags" => {
                        let inst = inst.ok_or("missing")?;
                        if json!(tags_of(&self.dom, inst)) != op["expect"] {
                            return Err("tags changed meanwhile".into());
                        }
                        let t: Vec<String> = op["value"].as_array().unwrap().iter().map(|t| t.as_str().unwrap().to_string()).collect();
                        self.dom.get_by_ref_mut(inst).unwrap().properties.insert(ustr("Tags"), Variant::Tags(Tags::from(t)));
                    }
                    "delete" => {
                        let inst = inst.ok_or("missing")?;
                        let i = self.dom.get_by_ref(inst).unwrap();
                        if i.class.as_str() != op["class"].as_str().unwrap_or("") || i.name != op["name"].as_str().unwrap_or("") || gid_of(&self.dom, i.parent()).as_deref() != op["parent"].as_str() {
                            return Err("changed meanwhile".into());
                        }
                        // as the plugin: never with an instance main keeps still inside
                        let keep: Vec<&str> = op["keep"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                        if subtree(&self.dom, inst).into_iter().any(|d| d != inst && gid_of(&self.dom, d).is_some_and(|g| keep.contains(&g.as_str()))) {
                            return Err("an instance main keeps is still inside it".into());
                        }
                        self.dom.destroy(inst);
                    }
                    "order" => {
                        // as the plugin: the listed children (by id, as `expect` says they are now)
                        // in main's order, in their own slots; the rest stay where they are
                        let inst = inst.ok_or("missing")?;
                        let list = |k: &str| -> Vec<String> { op[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect() };
                        let (want, expect) = (list("children"), list("expect"));
                        // (a generated subtree is the generator's: never moved)
                        let kids: Vec<Ref> = self.dom.get_by_ref(inst).unwrap().children().iter().copied().filter(|c| !derived_root(&self.dom, *c)).collect();
                        let named = |c: &Ref| gid_of(&self.dom, *c).filter(|g| expect.contains(g));
                        if kids.iter().filter_map(named).collect::<Vec<_>>() != expect {
                            return Err("its children were reordered meanwhile".into());
                        }
                        let mut next = want.iter();
                        let order: Vec<Ref> = kids
                            .iter()
                            .map(|c| match named(c) {
                                Some(_) => {
                                    let w = next.next().unwrap();
                                    *kids.iter().find(|k| gid_of(&self.dom, **k).as_deref() == Some(w.as_str())).unwrap()
                                }
                                None => *c,
                            })
                            .collect();
                        // as the plugin: only those past the longest start already in order move,
                        // and none when one of them is welded to an unanchored part
                        let mut kept = 0;
                        for c in &kids {
                            if order.get(kept) == Some(c) {
                                kept += 1;
                            }
                        }
                        if order[kept..].iter().any(|c| welded_loose(&self.dom, *c)) {
                            skipped = Some("welded unanchored parts; child order left as is");
                            return Ok(());
                        }
                        for c in order.into_iter().skip(kept) {
                            self.dom.transfer_within(c, inst);
                        }
                    }
                    other => return Err(format!("unknown op {other}")),
                }
                Ok(())
            })();
            results.push(match res {
                Ok(()) if skipped.is_some() => json!({"ok": true, "skipped": skipped}),
                Ok(()) => json!({"ok": true}),
                Err(e) => json!({"ok": false, "reason": e}),
            });
        }
        self.repoint(root, file);
        results
    }
}

/// The fake plugin of a copy: polls the outbox and runs world jobs against `place`.
struct Plugin {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Plugin {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn download(base: &str, session: &str, job: u64, unit: &str) -> WeakDom {
    let resp = AGENT.get(&format!("{base}/gate/world/blob?session={session}&job={job}&unit={unit}")).call().unwrap();
    let mut b = vec![];
    resp.into_reader().read_to_end(&mut b).unwrap();
    // Studio reads Opaque content rbx_binary can't: decode the copy that holds None there
    let b = gate::world::rbxm::read(&b).unwrap().decodable().unwrap_or(b);
    rbx_binary::from_reader(&b[..]).unwrap()
}

fn upload(base: &str, session: &str, job: u64, unit: &str, bytes: &[u8]) {
    // two parts, as the plugin sends 1 MB parts
    let mid = bytes.len() / 2;
    for (k, part) in [&bytes[..mid], &bytes[mid..]].iter().enumerate() {
        let url = format!("{base}/gate/world/blob?session={session}&job={job}&unit={unit}&part={k}&parts=2");
        AGENT.post(&url).send_bytes(part).unwrap();
    }
}

/// What the first half of a unit leaves for the second.
#[derive(Default)]
struct UnitState {
    root: Option<Ref>,
    written: bool,
    refs_only: bool,
    /// As the plugin: the indexes of the ops held for after the references (`afterRefs`).
    late: Vec<usize>,
}

/// As the plugin: the first half of a unit (find, write, ids); `finish` runs once every unit of
/// the job is written.
/// One world job as the fake plugin runs it.
struct JobCx<'a> {
    base: &'a str,
    session: &'a str,
    job: u64,
    kind: &'a str,
    place: &'a Mutex<Place>,
    shared: bool,
    /// A live read's options (`live`, src/world/live.rs), shared reads only.
    live: Option<&'a Value>,
    /// The shared place's attributes and the job's `lease`: a shared pull sets ids only while
    /// the lease is the place's.
    attrs: Option<&'a Attrs>,
    lease: &'a Value,
    before: Before,
}

/// As the plugin's `RefWalk.lostMark`: whether what stands at the path of a unit nothing is marked
/// as has half its mark, or a GateId on it or right under it that isn't another unit's.
fn lost_mark(dom: &WeakDom, id: &str, path: &str) -> bool {
    let Some(at) = resolve_path(dom, path) else { return false };
    let mark = |r: Ref| attr_str(dom, r, "GateUnit");
    if mark(at).is_some_and(|m| !m.is_empty() && m != id) {
        return false;
    }
    let ids = |r: Ref| gid_of(dom, r).is_some();
    mark(at).is_some() || tags_of(dom, at).iter().any(|t| t == "GateUnit") || ids(at) || dom.get_by_ref(at).unwrap().children().iter().any(|c| ids(*c) && mark(*c).is_none())
}

/// As the plugin's `RefWalk.blockRemoval`: why the unit at `root` may not go (None: it may).
fn block_removal(p: &Place, root: Ref, u: &Value) -> Option<String> {
    let class = |r: Ref| p.dom.get_by_ref(r).unwrap().class.to_string();
    let at = |r: Ref| path_of(&p.dom, r);
    let path = u["path"].as_str().unwrap();
    let twice = path_problem(&p.dom, root);
    if p.unit_root(u["id"].as_str().unwrap()) != [root] || at(root) != path || twice.is_some() {
        let twice = twice.filter(|_| at(root) == path).map(|w| format!("{w}: rename all but one"));
        return twice.or_else(|| Some(format!("it isn't the one thing at {path} any more (moved or renamed): put it back")));
    }
    if gid_of(&p.dom, root).is_none() || derived_root(&p.dom, root) {
        return Some("it has no GateId, or stands where gate removes nothing (a service, or something generated)".into());
    }
    if let Some(open) = p.open_inside(root) {
        return Some(open.replace("then push again", "then land again"));
    }
    if let Some(made) = copy_made(p, root).first() {
        return Some(format!("it holds content that isn't uploaded, so Git can't have it: {}", made["path"].as_str().unwrap()));
    }
    let all = subtree(&p.dom, root);
    for r in &all {
        if *r != root && attr_str(&p.dom, *r, "GateUnit").is_some() {
            return Some(format!("another unit's root is in it: {}. Move that one out first, then land again", at(*r)));
        }
        if class(*r) == "StyleSheet" {
            return Some(format!("it holds a StyleSheet ({}), and Studio lets no plugin see whether StarterGui uses it", at(*r)));
        }
    }
    // what a model generated has no ids of its own, and goes only while the model names a Generator
    let mut ids: HashMap<String, Ref> = HashMap::new();
    for r in scan(&p.dom, root) {
        let Some(id) = gid_of(&p.dom, r) else { return Some(format!("{} has no GateId, so Git doesn't have it", at(r))) };
        if let Some(first) = ids.get(&id) {
            let first = if at(*first) == at(r) { "another of that name".to_string() } else { at(*first) };
            return Some(format!("{} has the GateId of {first}, so Git has only one of them", at(r)));
        }
        let i = p.dom.get_by_ref(r).unwrap();
        let named = matches!(i.properties.get(&ustr("Generator")), Some(Variant::Ref(t)) if t.is_some());
        let parts = i.children().iter().any(|c| derived_root(&p.dom, *c) && !p.dom.get_by_ref(*c).unwrap().children().is_empty());
        if class(r) == "ProceduralModel" && !named && parts {
            return Some(format!("{} has generated parts but no Generator: nothing would make them again, and gate can't tell whether someone changed them", at(r)));
        }
        ids.insert(id, r);
    }
    let inside: HashSet<Ref> = all.into_iter().collect();
    for holder in subtree(&p.dom, p.dom.root_ref()).into_iter().skip(1) {
        let class = class(holder);
        let Some(names) = u["referenceProperties"][&class].as_array() else {
            return Some(format!("{} is a {class}, a class this gate doesn't know, so it can't tell whether that uses the unit (a newer gate may)", at(holder)));
        };
        for (k, v) in &p.dom.get_by_ref(holder).unwrap().properties {
            let Variant::Ref(to) = v else { continue };
            if to.is_none() || p.dom.get_by_ref(*to).is_none() || inside.contains(&holder) == inside.contains(to) || !names.iter().any(|n| n == k.as_str()) {
                continue;
            }
            if inside.contains(to) {
                return Some(format!("{}.{k} points into the unit, at {}", at(holder), at(*to)));
            }
            if !(class == "ProceduralModel" && k.as_str() == "Generator") {
                return Some(format!("{}.{k} points out of the unit, at {}", at(holder), at(*to)));
            }
        }
    }
    // Every place has a StarterGui, and Studio lets no plugin read these two of it.
    let asked = u["referenceProperties"]["StarterGui"].as_array().into_iter().flatten().filter_map(Value::as_str);
    if let Some(n) = asked.into_iter().find(|n| n.ends_with("StyleSheet")) {
        return Some(format!("StarterGui.{n} can't be read, so gate can't tell whether it uses the unit: The current thread cannot read '{n}' (lacking capability RobloxScript)"));
    }
    let (_, joints, warnings) = named_ties(&p.dom, root);
    joints.first().map(|j| format!("joint {} ties it to a part outside the unit", j["name"].as_str().unwrap())).or(warnings.into_iter().next())
}

fn world_unit(cx: &JobCx, u: &Value, st: &mut UnitState) -> Value {
    let JobCx { base, session, job, kind, place, shared, .. } = *cx;
    let id = u["id"].as_str().unwrap();
    let path = u["path"].as_str().unwrap();
    let mut p = place.lock().unwrap();
    let marked = p.unit_root(id);
    let mut r = json!({"unit": id});
    let mut root = marked.first().copied();
    if shared && kind == "read" && u["retirement"] == true {
        r["retirement"] = json!(true);
        // as `findUnit`: the one instance with its mark, else what is at the path, in words
        let at = match marked[..] {
            [one] => one,
            [] => {
                r["found"] = json!(false);
                if !p.no_remove_units {
                    r["lostMark"] = json!(lost_mark(&p.dom, u["id"].as_str().unwrap(), path));
                }
                if let Some(other) = resolve_path(&p.dom, path) {
                    r["why"] = json!(match attr_str(&p.dom, other, "GateUnit") {
                        Some(u) => format!("{path} is marked as unit {u}, not {id}"),
                        None => format!("the instance at {path} isn't marked as unit {id} yet: gate world pull {id} marks it and pulls it"),
                    });
                }
                return r;
            }
            _ => {
                let paths: Vec<String> = marked.iter().map(|r| path_of(&p.dom, *r)).collect();
                r["found"] = json!(false);
                r["why"] = json!(format!("several instances are marked as unit {id} ({}): remove the extra ones (or their GateUnit tag)", paths.join(", ")));
                return r;
            }
        };
        if p.no_remove_units {
            if path_of(&p.dom, at) != path || path_problem(&p.dom, at).is_some() {
                return json!({"unit": id, "error": "user_Gate.server.lua:4649: ambiguous or moved retirement root"});
            }
            r["identity"] = json!(format!("{at:?} in job {job}"));
            r["isolated"] = json!(true);
        } else {
            r["identity"] = json!(format!("{at:?}"));
            if u["checkRemoval"] == true {
                // (the plugin passes it over when it looks at what other repositories landed)
                if !u["record"].as_str().is_some_and(|k| cx.attrs.unwrap().lock().unwrap().contains_key(k)) {
                    return json!({"unit": id, "error": format!("gate didn't say which landed record is its own: {u}")});
                }
                let blocked = block_removal(&p, at, u);
                r["isolated"] = json!(blocked.is_none());
                p.candidate = blocked.is_none().then(|| u.clone());
                if let Some(why) = blocked {
                    r["blocked"] = json!(why);
                }
            }
        }
    }
    if shared && kind == "apply" && u["retire"] == true {
        let old = root.unwrap();
        let Some(read) = p.candidate.take().filter(|c| c["id"] == id && u["identity"] == format!("{old:?}")) else {
            return json!({"unit": id, "error": "another instance stands there than the one gate read"});
        };
        if u["expectFp"] != fingerprint(&serialize(&p.dom, old)) {
            return json!({"unit": id, "error": "it was changed right after gate read it"});
        }
        if let Some(why) = block_removal(&p, old, &read) {
            return json!({"unit": id, "error": why});
        }
        let own = format!("GateLanded_{}", cx.lease["name"].as_str().unwrap().strip_prefix("GateLandLease_").unwrap());
        if cx.attrs.unwrap().lock().unwrap().get(&own).map(String::as_str) != cx.lease["record"].as_str() {
            return json!({"unit": id, "error": "the place's landed record changed meanwhile"});
        }
        p.dom.destroy(old);
        return json!({"unit":id,"removed":true});
    }
    if shared && kind == "read" && cx.live.is_some() && u["byPath"] == true {
        // as the plugin: a live read of any subtree, marked or not, never marked by it
        root = resolve_path(&p.dom, path);
        if root.is_none() {
            return json!({"unit": id, "found": false});
        }
    }
    if !shared && kind == "read" && u["byPath"] == true && root.is_none() {
        // as the plugin (copy refresh --paths): a unit this copy never marked reads by its path
        root = resolve_path(&p.dom, path);
        if let Some(other) = root.and_then(|x| attr_str(&p.dom, x, "GateUnit")) {
            return json!({"unit": id, "found": false, "why": format!("{path} is marked as unit {other}, not {id}")});
        }
        if root.is_some() {
            r["unmarked"] = json!(true);
        }
    }
    if kind == "apply" && u["refsOnly"] == true {
        match root {
            Some(at) => {
                st.root = Some(at);
                st.refs_only = true;
            }
            None => r["refWarnings"] = json!([format!("unit {id} isn't in the place, so its references into replaced units weren't pointed again")]),
        }
        return r;
    }
    if kind == "apply" && u["refresh"] == true && !shared {
        // as the plugin (gate copy refresh --paths): the marked unit, or byPath the instance at
        // the path, replaced whole; nothing there: inserted at the path
        let file = download(base, session, job, id);
        let src = file.get_by_ref(file.root_ref()).unwrap().children()[0];
        let target = if u["byPath"] == true { resolve_path(&p.dom, path) } else { root };
        let parent = match target {
            Some(old) => {
                if let Some(fp) = u["expectFp"].as_str() {
                    if fingerprint(&serialize(&p.dom, old)) != fp {
                        return json!({"unit": id, "error": format!("{path} changed in the copy since gate read it; run the command again")});
                    }
                }
                let parent = p.dom.get_by_ref(old).unwrap().parent();
                p.dom.destroy(old);
                parent
            }
            None => resolve_path(&p.dom, path.rsplit_once('.').unwrap().0).unwrap(),
        };
        let new = copy_in(&file, src, &mut p.dom, parent);
        p.repoint(new, Some(&file));
        st.written = true;
        root = Some(new);
        r["results"] = json!([]);
    } else if kind == "apply" && (u["insertUnit"] == true || u["whole"] == true) {
        let file = download(base, session, job, id);
        let src = file.get_by_ref(file.root_ref()).unwrap().children()[0];
        let parent = if u["insertUnit"] == true {
            assert!(root.is_none());
            let parent_path = path.rsplit_once('.').unwrap().0;
            resolve_path(&p.dom, parent_path).unwrap()
        } else {
            let old = root.unwrap();
            if shared && path_of(&p.dom, old) != path {
                return json!({"unit": id, "error": format!("unit {id} is at {} now, not {path}; land again", path_of(&p.dom, old))});
            }
            if let Some(fp) = u["expectFp"].as_str() {
                if fingerprint(&serialize(&p.dom, old)) != fp {
                    return json!({"unit": id, "error": "changed since gate read it"});
                }
            }
            // nor while a script in it is open in an editor
            if let Some(why) = p.open_inside(old).filter(|_| !p.no_open_scripts) {
                return json!({"unit": id, "error": why.replace(", then push again", "")});
            }
            let parent = p.dom.get_by_ref(old).unwrap().parent();
            p.dom.destroy(old);
            parent
        };
        let new = copy_in(&file, src, &mut p.dom, parent);
        p.repoint(new, Some(&file));
        st.written = true;
        root = Some(new);
        r["results"] = json!([]);
        if shared {
            let now = serialize(&p.dom, new);
            drop(p);
            upload(base, session, job, &format!("{id}~written"), &now);
            p = place.lock().unwrap();
            for h in std::mem::take(&mut p.after_write) {
                h(&mut p);
            }
        }
    } else if root.is_none() {
        // adopt the instance at the path on a pull (in a copy) or an adopt
        match resolve_path(&p.dom, path) {
            Some(_) if shared && kind == "pull" => return json!({"unit": id, "found": false, "why": format!("the instance at {path} isn't marked as unit {id} in the shared place: no land put it there. With the person's yes, gate world adopt {id} --shared takes it over")}),
            Some(at) if shared && kind == "adopt" && !copy_made(&p, at).is_empty() => root = Some(at),
            Some(at) if kind == "pull" || kind == "adopt" => {
                set_attr(&mut p.dom, at, "GateUnit", Some(Variant::String(id.into())));
                let mut t = tags_of(&p.dom, at);
                t.push("GateUnit".into());
                p.dom.get_by_ref_mut(at).unwrap().properties.insert(ustr("Tags"), Variant::Tags(Tags::from(t)));
                root = Some(at);
            }
            Some(_) => return json!({"unit": id, "found": false, "why": format!("the instance at {path} isn't marked as unit {id} yet")}),
            None => return json!({"unit": id, "found": false}),
        }
    } else if kind == "apply" {
        let Some(root) = root else { unreachable!("a missing root took the branch above") };
        if p.no_pivot && u["merge"] != true && shared {
            return json!({"unit": id, "error": "gate land lands whole units or merges"});
        }
        // as the plugin: the whole unit as gate read it, or nothing
        if let Some(fp) = u["expectFp"].as_str() {
            if fingerprint(&serialize(&p.dom, root)) != fp {
                return json!({"unit": id, "error": "changed since gate read it"});
            }
        }
        // nor any of it while an op would close someone's editor
        if let Some(why) = p.open_for(root, &u["ops"]).filter(|_| !p.no_open_scripts) {
            return json!({"unit": id, "error": why});
        }
        let file = if u["blob"] == true { Some(download(base, session, job, id)) } else { None };
        st.written = true;
        // as the plugin: removals marked `afterRefs` wait for the references; their result
        // slots say so until then
        let all = u["ops"].as_array().unwrap();
        let (late, first): (Vec<usize>, Vec<usize>) = (0..all.len()).partition(|&i| all[i]["afterRefs"] == true);
        let ops: Vec<Value> = first.iter().map(|&i| all[i].clone()).collect();
        let res = p.apply_ops(root, &ops, file.as_ref(), shared);
        let mut results = vec![json!({"ok": false, "late": true, "reason": "held until the references were pointed, and not run"}); all.len()];
        for (n, &i) in first.iter().enumerate() {
            results[i] = res[n].clone();
        }
        r["results"] = json!(results);
        st.late = late;
        if shared {
            let now = serialize(&p.dom, root);
            p.written.insert(id.to_string(), now.clone());
            drop(p);
            upload(base, session, job, &format!("{id}~written"), &now);
            p = place.lock().unwrap();
            for h in std::mem::take(&mut p.after_write) {
                h(&mut p);
            }
        }
    }
    let root = root.unwrap();
    if kind == "pull" || kind == "adopt" {
        let all = scan(&p.dom, root);
        let index: HashMap<Ref, i64> = all.iter().enumerate().map(|(i, r)| (*r, i as i64)).collect();
        let nodes: Vec<Value> = all
            .iter()
            .map(|r| {
                let i = p.dom.get_by_ref(*r).unwrap();
                json!({"name": i.name, "class": i.class.as_str(), "gid": gid_of(&p.dom, *r), "parent": index.get(&i.parent()).copied().unwrap_or(-1)})
            })
            .collect();
        let root_path = path_of(&p.dom, root);
        drop(p);
        let (code, v) = post(base, "/gate/world/ids", json!({"session": session, "job": job, "unit": id, "nodes": nodes, "path": root_path}));
        assert_eq!(code, 200, "{v}");
        p = place.lock().unwrap();
        // as the plugin: content that isn't uploaded refuses before the first write there
        let made = copy_made(&p, root);
        if shared && !made.is_empty() {
            return json!({"unit": id, "found": true, "path": path_of(&p.dom, root), "unuploaded": made, "error": "as an older gate prints it"});
        }
        if shared && kind == "pull" && !v["set"].as_array().unwrap().is_empty() {
            // as the plugin: ids only under the land lease the job names, none for a refused unit
            let a = cx.attrs.expect("a shared pull in a copy").lock().unwrap();
            let held: Value = a.get(cx.lease["name"].as_str().unwrap_or("")).and_then(|l| serde_json::from_str(l).ok()).unwrap_or(Value::Null);
            if held["landId"].is_null() || held["landId"] != cx.lease["landId"] {
                return json!({"unit": id, "error": "the land lease isn't this pull's any more (it ran out, or a land took it), so no ids were set: pull again"});
            }
            assert!(v["refused"].as_array().unwrap().is_empty(), "serve gave ids for a unit it refused: {v}");
        }
        for pair in v["set"].as_array().unwrap() {
            let r = all[pair[0].as_u64().unwrap() as usize];
            set_attr(&mut p.dom, r, "GateId", Some(Variant::String(pair[1].as_str().unwrap().into())));
        }
        r["idsSet"] = json!(v["set"].as_array().unwrap().len());
        r["refused"] = json!(v["refused"].as_array().unwrap().iter().map(|x| json!({"path": path_of(&p.dom, all[x[0].as_u64().unwrap() as usize]), "why": x[1]})).collect::<Vec<_>>());
        let (refs, joints, warnings) = sidecars(&p, root, u, shared, kind == "adopt");
        r["refs"] = json!(refs);
        r["joints"] = json!(joints);
        r["warnings"] = json!(warnings);
    }
    st.root = Some(root);
    r
}

/// As the plugin: the references and joints to outside the unit, with the recorded ones
/// (`keepRecorded`; not for an `adopt`) whose other end this place lacks. Returns warnings too.
fn sidecars(p: &Place, root: Ref, u: &Value, shared: bool, adopt: bool) -> (Vec<Value>, Vec<Value>, Vec<String>) {
    let (mut refs, mut joints, mut warnings) = (outside_refs(&p.dom, root), outside_joints(&p.dom, root), vec![]);
    if adopt {
        return (refs, joints, warnings);
    }
    let place = if shared { "the shared place" } else { "this copy" };
    let ids = by_gid(&p.dom, root);
    for x in u["oldRefs"].as_array().into_iter().flatten() {
        let (inst, prop, target) = (x["instance"].as_str().unwrap(), x["property"].as_str().unwrap(), x["target"].as_str().unwrap());
        let Some(h) = ids.get(inst).copied() else { continue };
        let (empty, dangling) = match p.dom.get_by_ref(h).unwrap().properties.get(&ustr(prop)) {
            Some(Variant::Ref(t)) => (t.is_none() || p.dom.get_by_ref(*t).is_none(), t.is_some()),
            _ => (true, false),
        };
        // (a dropped unit's still names the instance that went, whatever has its place now)
        if empty && ((u["retirement"] == true && dangling) || resolve_path(&p.dom, target).is_none()) {
            refs.push(x.clone());
            warnings.push(format!("{}.{prop}: kept the recorded reference to {target}, which isn't in {place}", path_of(&p.dom, h)));
        }
    }
    for j in u["oldJoints"].as_array().into_iter().flatten() {
        let s = |k: &str| j[k].as_str().unwrap();
        let Some(&parent) = ids.get(s("parent")) else { continue };
        let have = p.dom.get_by_ref(parent).unwrap().children().iter().any(|c| p.dom.get_by_ref(*c).is_some_and(|i| i.name == s("name") && i.class.as_str() == s("class")));
        let parts = [s("part0"), s("part1")];
        let gone = parts.iter().any(|x| x.strip_prefix("gid:").is_some_and(|g| !ids.contains_key(g)));
        let lacks = parts.iter().find(|x| !x.is_empty() && !x.starts_with("gid:") && resolve_path(&p.dom, x).is_none());
        if let (false, false, Some(x)) = (have, gone, lacks) {
            joints.push(j.clone());
            warnings.push(format!("{}.{}: kept the recorded joint to {x}, which isn't in {place}", path_of(&p.dom, parent), s("name")));
        }
    }
    (refs, joints, warnings)
}

/// As the plugin's `pointUnit`: joints and references, then the removals held for after them
/// (only on a model whose Generator now points where the land meant it to).
fn point(cx: &JobCx, u: &Value, st: &UnitState, r: &mut Value) {
    let root = st.root.unwrap();
    let mut p = cx.place.lock().unwrap();
    let mut w = if st.refs_only { vec![] } else { restore_joints(&mut p.dom, root, &u["joints"]) };
    let Place { dom, now, .. } = &mut *p;
    let (pw, contended) = point_refs(dom, root, &u["refs"], st.refs_only, &cx.before, now);
    w.extend(pw);
    r["refWarnings"] = json!(w);
    if !contended.is_empty() {
        r["refsContended"] = json!(contended);
    }
    let ops = u["ops"].as_array().cloned().unwrap_or_default();
    let ids = by_gid(&p.dom, root);
    for &i in &st.late {
        let op = &ops[i];
        let g = op["gid"].as_str().unwrap_or("");
        let target = u["refs"].as_array().into_iter().flatten().find(|x| x["instance"] == g && x["property"] == "Generator").and_then(|x| x["target"].as_str()).and_then(|t| resolve_path(&p.dom, t));
        let now = ids.get(g).and_then(|h| match p.dom.get_by_ref(*h).unwrap().properties.get(&ustr("Generator")) {
            Some(Variant::Ref(t)) if t.is_some() => Some(*t),
            _ => None,
        });
        r["results"][i] = if target.is_some() && now == target {
            let mut x = p.apply_ops(root, std::slice::from_ref(op), None, cx.shared).remove(0);
            x["late"] = json!(true);
            x
        } else {
            json!({"ok": false, "late": true, "reason": "its Generator isn't where this land pointed it"})
        };
    }
}

/// As the plugin: the second half (serialization, stamp).
fn finish(cx: &JobCx, u: &Value, st: &UnitState, r: &mut Value) {
    let JobCx { base, session, job, kind, place, shared, .. } = *cx;
    let id = u["id"].as_str().unwrap();
    let root = st.root.unwrap();
    let mut p = place.lock().unwrap();
    if st.refs_only {
        return;
    }
    if kind == "read" && shared {
        if let Some(list) = u["inbound"].as_array().filter(|l| !l.is_empty()) {
            r["inbound"] = json!(inbound_refs(&p.dom, root, list));
        }
    }
    if st.written && std::mem::take(&mut p.fail_finish) {
        *r = json!({"unit": id, "error": "uploading unit failed", "written": true});
        return;
    }
    let budget = cx.live.map(|l| &l["budget"]).filter(|b| b.is_object());
    if shared {
        if !p.no_pivot {
            let mut can = if p.no_order { vec!["pivot"] } else { vec!["pivot", "order", "unuploaded"] };
            if !p.no_remove_units {
                can.push("removeUnits");
            }
            if !p.no_order && !p.no_open_scripts {
                can.push("openScripts");
            }
            r["features"] = json!(can);
        }
        // as the plugin: over the budget's instance count a live read doesn't serialize
        // (every instance that serializes, derived subtrees too)
        let n = subtree(&p.dom, root).len() as u64;
        if let Some(limit) = budget.and_then(|b| b["instances"].as_u64()).filter(|l| n > *l) {
            r["found"] = json!(true);
            r["path"] = json!(path_of(&p.dom, root));
            r["overBudget"] = json!({"instances": n, "limit": limit});
            return;
        }
        if kind != "pull" || r["refs"].is_null() {
            r["refs"] = json!(outside_refs(&p.dom, root));
        }
        if cx.live.is_some() {
            r["joints"] = json!(outside_joints(&p.dom, root));
        }
        if u["retirement"] == true {
            let (mut refs, _, warnings) = named_ties(&p.dom, root);
            if !p.no_remove_units {
                let (all, _, _) = sidecars(&p, root, u, true, false);
                let plain = outside_refs(&p.dom, root);
                refs.extend(all.into_iter().filter(|x| !plain.contains(x)));
            }
            (r["refs"], r["warnings"]) = (json!(refs), json!(warnings));
        }
    } else if kind == "read" && u["byPath"] == true {
        let (all, all_joints, _) = sidecars(&p, root, u, false, false);
        let (refs, joints) = (outside_refs(&p.dom, root), outside_joints(&p.dom, root));
        r["keptRefs"] = json!(all.iter().filter(|x| !refs.contains(x)).collect::<Vec<_>>());
        r["keptJoints"] = json!(all_joints.iter().filter(|x| !joints.contains(x)).collect::<Vec<_>>());
        (r["refs"], r["joints"]) = (json!(refs), json!(joints));
    }
    let bytes = serialize(&p.dom, root);
    let fp = fingerprint(&bytes);
    r["found"] = json!(true);
    r["blob"] = json!(true);
    r["fp"] = json!(fp);
    r["path"] = json!(path_of(&p.dom, root));
    // as the plugin: no stamp after refused ids, nor after a pull of copy-made content
    let mut clean = r["refused"].as_array().is_none_or(Vec::is_empty);
    if kind == "pull" || kind == "adopt" || (kind == "read" && (cx.live.is_some() || u["byPath"] == true)) {
        let inside = copy_made(&p, root);
        if !inside.is_empty() {
            r["unuploaded"] = json!(inside);
            clean = false;
        }
    }
    if shared {
    } else if kind == "read" {
        r["stamp"] = json!(p.stamps.get(id));
    } else if clean && u["noStamp"] != true {
        if p.stamp_after && (kind == "pull" || kind == "adopt") && u["stampAfter"] == true {
            r["stampAfter"] = json!(true);
        } else {
            p.stamps.insert(id.to_string(), fp);
        }
    }
    let bytes = if p.garble.contains(id) { b"1a

not a model".to_vec() } else { bytes };
    drop(p);
    upload(base, session, job, id, &bytes);
}

/// As the plugin's `runWorld`: every unit written first, then each finished.
fn world_job(base: &str, session: &str, job: u64, w: &Value, place: &Mutex<Place>, attrs: Option<&Attrs>) -> Vec<Value> {
    if let (true, Some(attrs)) = (w["terrain"].is_object(), attrs) {
        return shared_terrain_job(base, session, job, w, place, attrs);
    }
    if w["terrain"].is_object() {
        return terrain_job(base, session, job, w, place);
    }
    let kind = w["kind"].as_str().unwrap();
    let shared = w["shared"] == true;
    if kind == "assets" {
        return assets_job(w, place);
    }
    if kind == "apply" {
        let hooks = std::mem::take(&mut place.lock().unwrap().before_apply);
        for h in hooks {
            h(&mut place.lock().unwrap());
        }
    }
    let units = w["units"].as_array().unwrap();
    if kind == "apply" && !shared && place.lock().unwrap().stamp_after && !units.is_empty() && units.iter().all(|u| u["stamp"].is_string()) {
        // as WorldMirror.check.stampUnits: stamp what still holds the pulled fingerprint
        let mut p = place.lock().unwrap();
        return units
            .iter()
            .map(|u| {
                let id = u["id"].as_str().unwrap();
                let roots = p.unit_root(id);
                let same = roots.len() == 1 && fingerprint(&serialize(&p.dom, roots[0])) == u["stamp"].as_str().unwrap();
                if same {
                    p.stamps.insert(id.to_string(), u["stamp"].as_str().unwrap().to_string());
                }
                json!({"unit": id, "stamped": same})
            })
            .collect();
    }
    let mut states: Vec<UnitState> = units.iter().map(|_| UnitState::default()).collect();
    let live = w.get("live").filter(|l| shared && l.is_object());
    let before = refs_before(&place.lock().unwrap(), units);
    let cx = JobCx { base, session, job, kind, place, shared, live, attrs, lease: &w["lease"], before };
    let mut results: Vec<Value> = units.iter().zip(states.iter_mut()).map(|(u, st)| world_unit(&cx, u, st)).collect();
    // (the plugin waits the settle here, and again after held removals: the fake's Studio does
    // what it does at once, in `apply_ops`)
    if kind == "apply" {
        for (k, u) in units.iter().enumerate() {
            if states[k].root.is_some() {
                point(&cx, u, &states[k], &mut results[k]);
            }
        }
    }
    for (k, u) in units.iter().enumerate() {
        if states[k].root.is_some() {
            finish(&cx, u, &states[k], &mut results[k]);
        }
    }
    results
}

/// [`path_in_unit`] as the plugin's `Assets.find` words it: the second and later of same-named
/// siblings numbered (`Rock[2]`).
fn asset_path(dom: &WeakDom, root: Ref, r: Ref) -> String {
    let i = dom.get_by_ref(r).unwrap();
    if r == root {
        return i.name.clone();
    }
    let same: Vec<Ref> = dom.get_by_ref(i.parent()).unwrap().children().iter().copied().filter(|c| dom.get_by_ref(*c).unwrap().name == i.name).collect();
    let k = same.iter().position(|c| *c == r).unwrap() + 1;
    let above = asset_path(dom, root, i.parent());
    if k == 1 { format!("{above}.{}", i.name) } else { format!("{above}.{}[{k}]", i.name) }
}

/// As the plugin's `Assets.run`: every copy-made mesh under each unit uploaded (asset ids from
/// 900001) and swapped in (ApplyMesh: the same instance, now with the asset's MeshContent), `max`
/// per job (the rest counted in `left`), `skip` left out, a `known` id with the same source
/// (`fnv-<path>` here) swapped in again without an upload.
fn assets_job(w: &Value, place: &Mutex<Place>) -> Vec<Value> {
    use rbx_dom_weak::types::Content;
    let mut p = place.lock().unwrap();
    let mut out = vec![];
    for u in w["units"].as_array().unwrap() {
        let id = u["id"].as_str().unwrap();
        let Some(root) = p.unit_root(id).first().copied().or_else(|| resolve_path(&p.dom, u["path"].as_str().unwrap())) else {
            out.push(json!({"unit": id, "found": false, "uploads": [], "left": 0}));
            continue;
        };
        let mut uploads = vec![];
        let (max, mut left) = (u["max"].as_u64().unwrap_or(40) as usize, 0);
        let listed = |l: &Value, path: &str, prop: &str| l.as_array().is_some_and(|l| l.iter().any(|k| k["path"] == path && k["property"] == prop));
        for x in subtree(&p.dom, root) {
            let Some(prop) = p.editable.get(&x).cloned() else { continue };
            let path = asset_path(&p.dom, root, x);
            if listed(&u["skip"], &path, &prop) {
                continue;
            }
            if uploads.len() >= max {
                left += 1;
                continue;
            }
            let source = format!("fnv-{path}");
            let mut up = json!({"path": path, "gid": gid_of(&p.dom, x), "class": p.dom.get_by_ref(x).unwrap().class.as_str(), "property": prop, "type": "Mesh", "kind": "Object", "source": source});
            let known = u["known"].as_array().and_then(|l| l.iter().find(|k| k["path"] == path.as_str() && k["property"] == prop.as_str() && k["source"] == source.as_str())).and_then(|k| k["assetId"].as_u64());
            let asset = match known {
                Some(a) => {
                    up["reused"] = json!(true);
                    a
                }
                None => {
                    p.asset_calls.push(json!({"path": path, "property": prop, "creator": u["creator"]}));
                    if p.fail_uploads.contains(&path) {
                        up["error"] = json!("User is not authorized to create assets for this group");
                        uploads.push(up);
                        continue;
                    }
                    900_000 + p.asset_calls.len() as u64
                }
            };
            up["assetId"] = json!(asset);
            if p.fail_swaps.contains(&path) {
                up["error"] = json!(format!("uploaded as asset {asset}, but the swap failed: ApplyMesh refused"));
                uploads.push(up);
                continue;
            }
            p.editable.remove(&x);
            p.dom.get_by_ref_mut(x).unwrap().properties.insert(ustr(&prop), Variant::Content(Content::from_uri(format!("rbxassetid://{asset}"))));
            up["swapped"] = json!(true);
            up["how"] = json!("ApplyMesh");
            uploads.push(up);
        }
        out.push(json!({"unit": id, "found": true, "path": path_of(&p.dom, root), "uploads": uploads, "left": left}));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// terrain (W7): the fake copy's Workspace.Terrain, packed as the plugin packs it

/// A voxel grid and a slot table, as `Terrain` holds them. Slots 2 and 3 are Grass and Rock, as
/// in a fresh place's defaults (the real defaults fill 2-22).
struct FakeTerrain {
    voxels: HashMap<[i32; 3], (u8, f32, f32)>,
    /// slot -> `{material, variant, color}`
    slots: BTreeMap<u8, Value>,
    /// MaterialVariants the place has (a slot naming another can't be set).
    variants: HashSet<String>,
    /// `slot <n>`, `reset <n>`, `paste <x_y_z>`, `merge <x_y_z> <voxels>` in the order they
    /// happened.
    log: Vec<String>,
    /// The next merge's `WriteVoxelChannels` throws after this many runs (W8: many writes aren't
    /// one atomic write).
    throw_after_runs: Option<usize>,
}

impl Default for FakeTerrain {
    fn default() -> FakeTerrain {
        let mut slots = BTreeMap::new();
        slots.insert(2, json!({"material": "Grass", "variant": "", "color": [0.2, 0.5, 0.1]}));
        slots.insert(3, json!({"material": "Rock", "variant": "", "color": [0.4, 0.4, 0.4]}));
        FakeTerrain { voxels: HashMap::new(), slots, variants: HashSet::new(), log: vec![], throw_after_runs: None }
    }
}

impl FakeTerrain {
    fn set(&mut self, p: [i32; 3], m: u8, so: f32, lo: f32) {
        if m == 0 && so == 0.0 && lo == 0.0 {
            self.voxels.remove(&p);
        } else {
            self.voxels.insert(p, (m, so, lo));
        }
    }

    /// Fills voxels `lo..hi` (exclusive) with material `m`.
    fn fill(&mut self, lo: [i32; 3], hi: [i32; 3], m: u8) {
        for x in lo[0]..hi[0] {
            for y in lo[1]..hi[1] {
                for z in lo[2]..hi[2] {
                    self.set([x, y, z], m, if m == 0 { 0.0 } else { 1.0 }, 0.0);
                }
            }
        }
    }

    /// The box at `corner` (voxels), packed (`ReadVoxelChannels` + the plugin's pack).
    fn read(&self, corner: [i32; 3]) -> Vec<u8> {
        let mut v = gate::world::terrain::Vox::air();
        for (p, (m, so, lo)) in &self.voxels {
            let d = [p[0] - corner[0], p[1] - corner[1], p[2] - corner[2]];
            if d.iter().all(|c| (0..32).contains(c)) {
                let i = gate::world::terrain::index(d[0] as usize, d[1] as usize, d[2] as usize);
                (v.material[i], v.solid[i], v.liquid[i]) = (*m, *so, *lo);
            }
        }
        v.encode()
    }

    /// PasteRegion(region, corner, true): every voxel of the box, empty ones too.
    fn paste(&mut self, corner: [i32; 3], region: &gate::world::terrain::Vox) {
        for z in 0..32 {
            for y in 0..32 {
                for x in 0..32 {
                    let i = gate::world::terrain::index(x, y, z);
                    self.set([corner[0] + x as i32, corner[1] + y as i32, corner[2] + z as i32], region.material[i], region.solid[i], region.liquid[i]);
                }
            }
        }
    }

    fn slot(&self, n: u8) -> Value {
        self.slots.get(&n).cloned().unwrap_or(Value::Null)
    }

    /// `TerrainBoxes.setSlot`: why not, None when done.
    fn slot_op(&mut self, op: &Value) -> Option<String> {
        let n = op["slot"].as_u64().unwrap() as u8;
        if !same_slot(&self.slot(n), &op["expect"]) {
            return Some("it changed since gate read it".to_string());
        }
        if op["set"].is_null() {
            self.slots.remove(&n);
            self.log.push(format!("reset {n}"));
        } else if op["set"]["variant"].as_str().is_some_and(|v| !v.is_empty() && !self.variants.contains(v)) {
            return Some(format!("MaterialVariant {} was not found", op["set"]["variant"]));
        } else {
            self.slots.insert(n, op["set"].clone());
            self.log.push(format!("slot {n}"));
        }
        None
    }

    fn slot_list(&self) -> Value {
        json!(self.slots.iter().map(|(n, s)| json!({"slot": n, "material": s["material"], "variant": s["variant"], "color": s["color"]})).collect::<Vec<_>>())
    }
}

/// CopyRegion serialized: a stand-in rbxm (a TerrainRegion is opaque to gate) carrying the
/// box's packed channels.
fn region_bytes(vox: &[u8]) -> Vec<u8> {
    use base64::Engine;
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let r = dom.insert(root, InstanceBuilder::new("Folder").with_name("TerrainRegion").with_property("Attributes", Attributes::new().with("Cells", base64::engine::general_purpose::STANDARD.encode(vox))));
    let mut out = vec![];
    rbx_binary::to_writer(&mut out, &dom, &[r]).unwrap();
    out
}

fn region_vox(bytes: &[u8]) -> Vec<u8> {
    use base64::Engine;
    let dom = rbx_binary::from_reader(bytes).unwrap();
    let r = dom.root().children()[0];
    let cells = match attrs_of(&dom, r).get("Cells").cloned() {
        Some(Variant::String(c)) => c.into_bytes(),
        Some(Variant::BinaryString(c)) => AsRef::<[u8]>::as_ref(&c).to_vec(),
        other => panic!("not a region: {other:?}"),
    };
    base64::engine::general_purpose::STANDARD.decode(cells).unwrap()
}

fn same_slot(a: &Value, b: &Value) -> bool {
    if a.is_null() || b.is_null() {
        return a.is_null() && b.is_null();
    }
    a["material"] == b["material"] && a["variant"].as_str().unwrap_or("") == b["variant"].as_str().unwrap_or("") && a["color"] == b["color"]
}

/// A terrain job as the plugin runs it (`TerrainBoxes.run`).
fn terrain_job(base: &str, session: &str, job: u64, w: &Value, place: &Mutex<Place>) -> Vec<Value> {
    use gate::world::terrain::fp;
    let kind = w["kind"].as_str().unwrap();
    let t = &w["terrain"];
    let boxes = t["boxes"].as_array().cloned().unwrap_or_default();
    assert!(w["shared"] != true && w["units"].as_array().is_some_and(Vec::is_empty), "a terrain job the plugin refuses: {w}");
    let mut results = vec![];
    let mut failed_slots: HashMap<u64, String> = HashMap::new();
    if kind == "apply" {
        let hooks = std::mem::take(&mut place.lock().unwrap().before_apply);
        for h in hooks {
            h(&mut place.lock().unwrap());
        }
    }
    if kind == "apply" && t["slots"].is_array() {
        let mut rs = vec![];
        let mut p = place.lock().unwrap();
        for op in t["slots"].as_array().unwrap() {
            let n = op["slot"].as_u64().unwrap() as u8;
            let why = p.terrain.slot_op(op);
            rs.push(match &why {
                Some(w) => json!({"ok": false, "reason": w}),
                None => json!({"ok": true}),
            });
            if let Some(w) = why {
                failed_slots.insert(n as u64, w);
            }
        }
        let after = p.terrain.slot_list();
        if let Some(base) = t["stampSlots"].as_array() {
            // the slots an op wrote as they are now, the others as the CLI says
            let wrote = |s: &&Value| rs.iter().zip(t["slots"].as_array().unwrap()).any(|(r, op)| r["ok"] == true && op["slot"] == s["slot"]);
            let list: Vec<&Value> = base.iter().filter(|s| !wrote(s)).chain(after.as_array().unwrap().iter().filter(wrote)).collect();
            p.stamps.insert("terrain:slots".into(), json!(list).to_string());
        }
        results.push(json!({"unit": "~slots", "results": rs, "slots": after}));
    } else if t["slots"] == true {
        let p = place.lock().unwrap();
        let list = p.terrain.slot_list();
        results.push(json!({"unit": "~slots", "slots": list, "stamp": p.stamps.get("terrain:slots")}));
    }
    // after a pull wrote its files: the stamps, where the copy still holds what was pulled
    if kind == "apply" {
        let mut p = place.lock().unwrap();
        for e in t["stamp"].as_array().into_iter().flatten() {
            let c: Vec<i32> = e["corner"].as_array().unwrap().iter().map(|x| x.as_i64().unwrap() as i32).collect();
            let same = fp(&p.terrain.read([c[0], c[1], c[2]])) == e["fp"].as_str().unwrap();
            let id = e["id"].as_str().unwrap().to_string();
            if same {
                p.stamps.insert(format!("terrain:{id}"), e["fp"].as_str().unwrap().to_string());
            }
            results.push(json!({"unit": id, "stamped": same}));
        }
        if let Some(want) = t["slotsStamp"].as_array() {
            let now = p.terrain.slot_list();
            let same = now.as_array().unwrap().len() == want.len() && now.as_array().unwrap().iter().zip(want).all(|(a, b)| a["slot"] == b["slot"] && same_slot(a, b));
            if same {
                p.stamps.insert("terrain:slots".into(), now.to_string());
            }
            results.push(json!({"unit": "~slots", "stamped": same}));
        }
    }
    for b in boxes {
        let id = b["id"].as_str().unwrap().to_string();
        let c: Vec<i32> = b["corner"].as_array().unwrap().iter().map(|x| x.as_i64().unwrap() as i32).collect();
        let corner = [c[0], c[1], c[2]];
        match kind {
            "read" => {
                let (vox, stamp) = {
                    let p = place.lock().unwrap();
                    (p.terrain.read(corner), p.stamps.get(&format!("terrain:{id}")).cloned())
                };
                let f = fp(&vox);
                let mut r = json!({"unit": id, "fp": f, "stamp": stamp});
                if b["have"].as_str() != Some(f.as_str()) {
                    upload(base, session, job, &format!("{id}.vox"), &vox);
                    r["blob"] = json!(true);
                }
                results.push(r);
            }
            "pull" => {
                let (vox, garbled) = {
                    let p = place.lock().unwrap();
                    (p.terrain.read(corner), p.garble.contains(&id))
                };
                let f = fp(&vox);
                let mut r = json!({"unit": id, "fp": f});
                if b["have"].as_str() != Some(f.as_str()) {
                    upload(base, session, job, &format!("{id}.vox"), if garbled { b"not a .vox at all" } else { &vox });
                    r["blob"] = json!(true);
                }
                upload(base, session, job, &format!("{id}.rbxm"), &region_bytes(&vox));
                results.push(r);
            }
            _ => {
                if let Some(n) = b["uses"].as_array().into_iter().flatten().filter_map(Value::as_u64).find(|n| failed_slots.contains_key(n)) {
                    results.push(json!({"unit": id, "error": format!("not written: the box uses slot {n}, which wasn't set ({})", failed_slots[&n])}));
                    continue;
                }
                let resp = AGENT.get(&format!("{base}/gate/world/blob?session={session}&job={job}&unit={id}.rbxm")).call().unwrap();
                let mut bytes = vec![];
                resp.into_reader().read_to_end(&mut bytes).unwrap();
                let region = gate::world::terrain::Vox::decode(&region_vox(&bytes)).unwrap();
                let after = {
                    let mut p = place.lock().unwrap();
                    if b["expectFp"].as_str().is_some_and(|e| *e != fp(&p.terrain.read(corner))) {
                        drop(p);
                        results.push(json!({"unit": id, "error": "the copy's box changed since gate read it; nothing was written: push again"}));
                        continue;
                    }
                    p.terrain.paste(corner, &region);
                    p.terrain.log.push(format!("paste {id}"));
                    let after = p.terrain.read(corner);
                    p.stamps.insert(format!("terrain:{id}"), fp(&after));
                    after
                };
                upload(base, session, job, &format!("{id}.vox"), &after);
                results.push(json!({"unit": id, "fp": fp(&after), "written": true, "blob": true}));
            }
        }
    }
    results
}

/// A terrain job in the shared place as the plugin runs it (`TerrainBoxes.landRefusal`,
/// `TerrainBoxes.landAll`): never a stamp, writes only under the lease it names.
fn shared_terrain_job(base: &str, session: &str, job: u64, w: &Value, place: &Mutex<Place>, attrs: &Attrs) -> Vec<Value> {
    use gate::world::terrain::{fp, Vox};
    let kind = w["kind"].as_str().unwrap();
    let t = &w["terrain"];
    assert!(w["units"].as_array().is_some_and(Vec::is_empty), "a terrain job the plugin refuses: {w}");
    assert!(["stamp", "slotsStamp", "stampSlots"].iter().all(|k| t[*k].is_null()), "a land stamps nothing in the place: {w}");
    let boxes = t["boxes"].as_array().cloned().unwrap_or_default();
    let hooks = |after: bool| {
        let h = {
            let mut p = place.lock().unwrap();
            std::mem::take(if after { &mut p.after_write } else { &mut p.before_apply })
        };
        h.into_iter().for_each(|h| h(&mut place.lock().unwrap()));
    };
    let corner = |b: &Value| {
        let c: Vec<i32> = b["corner"].as_array().unwrap().iter().map(|x| x.as_i64().unwrap() as i32).collect();
        [c[0], c[1], c[2]]
    };
    let lease_lost = || {
        let a = attrs.lock().unwrap();
        let held: Value = a.get(t["lease"]["name"].as_str().unwrap_or("")).and_then(|l| serde_json::from_str(l).ok()).unwrap_or(Value::Null);
        held["landId"].is_null() || held["landId"] != t["lease"]["landId"]
    };
    let mut results = vec![];
    assert!(kind != "adopt" || !lease_lost(), "an adopt without the lease: {w}");
    if kind == "apply" {
        hooks(false);
    } else if t["slots"] == true {
        let p = place.lock().unwrap();
        let features = if p.no_terrain_merge { json!([]) } else { json!(["terrainMerge"]) };
        results.push(json!({"unit": "~slots", "slots": p.terrain.slot_list(), "features": features}));
    }
    if let (true, Some(ops)) = (kind == "apply", t["slots"].as_array()) {
        assert!(boxes.is_empty(), "a land's slots come in their own job: {w}");
        let rs: Vec<Value> = ops
            .iter()
            .map(|op| match if lease_lost() { Some("the land lease isn't this land's any more".to_string()) } else { place.lock().unwrap().terrain.slot_op(op) } {
                Some(why) => json!({"ok": false, "reason": why}),
                None => json!({"ok": true}),
            })
            .collect();
        hooks(true);
        return vec![json!({"unit": "~slots", "results": rs, "slots": place.lock().unwrap().terrain.slot_list()})];
    }
    let mut pasted = vec![];
    for b in &boxes {
        let id = b["id"].as_str().unwrap().to_string();
        let at = corner(b);
        if kind != "apply" {
            let vox = place.lock().unwrap().terrain.read(at);
            let f = fp(&vox);
            let mut r = json!({"unit": id, "fp": f});
            let has = b["have"] == true || b["have"].as_str() == Some(&f) || b["have"].as_array().is_some_and(|l| l.contains(&json!(f)));
            if !has {
                upload(base, session, job, &format!("{id}.vox"), &vox);
                r["blob"] = json!(true);
            }
            if kind == "adopt" {
                upload(base, session, job, &format!("{id}.rbxm"), &region_bytes(&vox));
            }
            results.push(r);
            continue;
        }
        if b["merge"] == true {
            // `TerrainBoxes.merge`: the write set's runs into the live box, restored when a run
            // throws or the read-back isn't `mergedFp`
            let runs = gate::world::terrain_merge::decode_runs(&download_raw(base, session, job, &format!("{id}.runs"))).unwrap();
            let mut p = place.lock().unwrap();
            let expect = |n: &Value| t["expectSlots"].as_array().unwrap().iter().find(|s| s["slot"] == *n).cloned().unwrap_or(Value::Null);
            let used: BTreeSet<u8> = runs.iter().flat_map(|(_, vs)| vs.iter().map(|v| v.0)).filter(|m| *m >= 2).collect();
            let why = if lease_lost() {
                Some("the land lease isn't this land's any more, so nothing more was written: land again".to_string())
            } else if let Some(n) = b["uses"].as_array().unwrap().iter().find(|n| !same_slot(&p.terrain.slot(n.as_u64().unwrap() as u8), &expect(n))) {
                Some(format!("material slot {n}, which the box uses, changed since gate read it; nothing of the box was written: land again"))
            } else if let Some(n) = used.iter().find(|n| p.terrain.slot(**n).is_null()) {
                Some(format!("material slot {n}, which main's voxels in the box use, is empty in this place; nothing of the box was written: land again"))
            } else if b["expectFp"] != json!(fp(&p.terrain.read(at))) {
                Some("the box changed since gate read it (someone painted it while the land ran); nothing of it was written: land again".into())
            } else {
                None
            };
            if let Some(why) = why {
                results.push(json!({"unit": id, "error": why}));
                continue;
            }
            let old = Vox::decode(&p.terrain.read(at)).unwrap();
            let throw = p.terrain.throw_after_runs.take();
            let mut threw = false;
            for (k, (i, vs)) in runs.iter().enumerate() {
                if throw == Some(k) {
                    threw = true;
                    break;
                }
                for (n, v) in vs.iter().enumerate() {
                    let [x, y, z] = gate::world::terrain_merge::at(*i);
                    let (m, so, lo) = gate::world::terrain_merge::norm(v.0, v.1, v.2);
                    p.terrain.set([at[0] + x as i32, at[1] + y as i32, at[2] + (z + n) as i32], m, so, lo);
                }
            }
            if threw || b["mergedFp"] != json!(fp(&p.terrain.read(at))) {
                p.terrain.paste(at, &old);
                results.push(json!({"unit": id, "error": "main's voxels didn't read back as written, so the box was put back as it was: land again"}));
                continue;
            }
            let n: usize = runs.iter().map(|(_, vs)| vs.len()).sum();
            p.terrain.log.push(format!("merge {id} {n}"));
            pasted.push(b.clone());
            continue;
        }
        let region = Vox::decode(&region_vox(&download_raw(base, session, job, &format!("{id}.rbxm")))).unwrap();
        let mut p = place.lock().unwrap();
        let expect = |n: &Value| t["expectSlots"].as_array().unwrap().iter().find(|s| s["slot"] == *n).cloned().unwrap_or(Value::Null);
        let why = if lease_lost() {
            Some("the land lease isn't this land's any more, so nothing more was written: land again".to_string())
        } else if let Some(n) = b["uses"].as_array().unwrap().iter().find(|n| !same_slot(&p.terrain.slot(n.as_u64().unwrap() as u8), &expect(n))) {
            Some(format!("material slot {n}, which the box uses, changed since gate read it; nothing of the box was written: land again"))
        } else if b["expectFp"] != json!(fp(&p.terrain.read(at))) {
            Some("the box changed since gate read it (someone painted it while the land ran); nothing of it was written: land again".into())
        } else if b["oursFp"] != json!(fp(&region.encode())) {
            Some(format!("main's {id}.rbxm doesn't paste as its .vox (the two come from different commits?), so the box was put back as it was"))
        } else {
            None
        };
        if let Some(why) = why {
            results.push(json!({"unit": id, "error": why}));
            continue;
        }
        p.terrain.paste(at, &region);
        p.terrain.log.push(format!("paste {id}"));
        pasted.push(b.clone());
    }
    if kind == "apply" {
        hooks(true); // (the plugin waits the settle here)
    }
    for b in pasted {
        let id = b["id"].as_str().unwrap();
        let vox = place.lock().unwrap().terrain.read(corner(&b));
        let mut r = json!({"unit": id, "fp": fp(&vox), "written": true});
        let want = if b["merge"] == true { &b["mergedFp"] } else { &b["oursFp"] };
        if *want != r["fp"] {
            upload(base, session, job, &format!("{id}.vox"), &vox);
            r["blob"] = json!(true);
        }
        results.push(r);
    }
    results
}

/// `ServerStorage`'s attributes of the shared place, as every PC's Studio sees them.
type Attrs = Arc<Mutex<BTreeMap<String, String>>>;

/// The plugin's record ops (see `tests/land.rs`), on a fixed server clock.
fn record_ops(attrs: &mut BTreeMap<String, String>, ops: &[Value]) -> Vec<Value> {
    let now = 1_764_806_400.0;
    let mut out = vec![];
    let mut failed = false;
    for op in ops {
        if failed {
            out.push(json!({"ok": false, "reason": "skipped", "now": now}));
            continue;
        }
        let name = op["name"].as_str().unwrap_or("");
        let held = |t: Option<&String>| -> Option<String> {
            let l: Value = serde_json::from_str(t?).ok()?;
            (l["until"].as_f64()? > now).then(|| l["landId"].as_str().unwrap_or("").to_string())
        };
        let (ok, mut a) = match op["op"].as_str().unwrap() {
            "landRead" => {
                let mut values = serde_json::Map::new();
                for n in op["names"].as_array().unwrap().iter().filter_map(Value::as_str) {
                    if let Some(v) = attrs.get(n) {
                        values.insert(n.into(), json!(v));
                    }
                }
                (true, json!({"values": values}))
            }
            "landLease" => match held(attrs.get(name)) {
                Some(h) if h != op["landId"].as_str().unwrap() => (false, json!({"reason": "held", "value": attrs.get(name)})),
                _ => {
                    let text = json!({"holder": op["holder"], "landId": op["landId"], "until": now + op["ttl"].as_f64().unwrap()}).to_string();
                    attrs.insert(name.into(), text.clone());
                    (true, json!({"value": text}))
                }
            },
            "landRelease" => {
                let ours = attrs.get(name).and_then(|t| serde_json::from_str::<Value>(t).ok()).is_none_or(|l| l["landId"] == op["landId"]);
                if ours {
                    attrs.remove(name);
                }
                (ours, json!({}))
            }
            "landRecord" => {
                let l: Value = attrs.get(op["lease"].as_str().unwrap()).and_then(|t| serde_json::from_str(t).ok()).unwrap_or(Value::Null);
                if l["landId"] != op["landId"] {
                    (false, json!({"reason": "lease lost"}))
                } else if attrs.get(name).map(String::as_str) != op["expect"].as_str() {
                    (false, json!({"reason": "record changed", "value": attrs.get(name)}))
                } else {
                    let mut rec = op["value"].clone();
                    rec["at"] = json!(now);
                    attrs.insert(name.into(), rec.to_string());
                    (true, json!({"value": rec.to_string()}))
                }
            }
            "landMinGate" => {
                attrs.insert("GateMinGate".into(), op["value"].as_str().unwrap().into());
                (true, json!({"value": op["value"]}))
            }
            other => (false, json!({"reason": format!("unknown record op {other}")})),
        };
        a["ok"] = json!(ok);
        a["now"] = json!(now);
        out.push(a);
        failed = !ok;
    }
    out
}

impl Plugin {
    fn run(base: &str, session: &str, place: Arc<Mutex<Place>>) -> Plugin {
        Plugin::run_with(base, session, place, None)
    }

    /// The shared place's plugin: world jobs, pushes and record jobs.
    fn shared(base: &str, session: &str, place: Arc<Mutex<Place>>, attrs: Attrs) -> Plugin {
        Plugin::run_with(base, session, place, Some(attrs))
    }

    fn run_with(base: &str, session: &str, place: Arc<Mutex<Place>>, attrs: Option<Attrs>) -> Plugin {
        let stop = Arc::new(AtomicBool::new(false));
        let (base, mut session, st) = (base.to_string(), session.to_string(), stop.clone());
        let handle = std::thread::spawn(move || {
            while !st.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(30));
                let out = get(&base, &format!("/gate/outbox?session={session}"));
                let Some(job) = out["job"].as_u64() else { continue };
                if out["record"] == true {
                    let attrs = attrs.as_ref().expect("a record job in a copy");
                    let results = record_ops(&mut attrs.lock().unwrap(), out["ops"].as_array().unwrap());
                    let ga = json!(attrs.lock().unwrap().clone());
                    post_report(&base, &session, &place);
                    post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results, "gateAttrs": ga}));
                    continue;
                }
                if out["world"]["models"] == true {
                    // a push's read of its models: in any place or copy (it only reads)
                    let results = model_read_job(&base, &session, job, &out["world"], &place);
                    post_report(&base, &session, &place);
                    post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results}));
                    continue;
                }
                if out["world"]["copyRead"] == true {
                    // gate view --copy: reads only, and only in an agent's copy
                    let results = copy_read_job(&base, &session, job, &out["world"], &place, attrs.is_some());
                    post_report(&base, &session, &place);
                    post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results}));
                    continue;
                }
                if out["regen"].is_object() {
                    // nothing generated twice here: the plugin finds none
                    assert!(attrs.is_some(), "a regen job in a copy: {out}");
                    let r = json!({"doubled": 0, "repaired": [], "stillDoubled": [], "skipped": [], "empty": []});
                    post(&base, "/gate/applied", json!({"session": session, "job": job, "results": [r]}));
                    continue;
                }
                if let Some(w) = out.get("world") {
                    // as the plugin: shared jobs only in the real place, copy jobs only in copies
                    assert_eq!(w["shared"] == true, attrs.is_some(), "a world job in the wrong kind of place: {out}");
                }
                if out["world"]["kind"] == "assets" {
                    let mut p = place.lock().unwrap();
                    p.asset_jobs.push(out["world"]["units"].clone());
                    if let Some((_, copy)) = p.lose_assets_job.clone().filter(|(n, _)| *n == p.asset_jobs.len()) {
                        drop(p);
                        let copy = copy.as_str();
                        let b = json!({"protocol": gate::PROTOCOL, "placeId": 0, "placeName": "P", "client": copy, "copy": {"id": copy, "sourcePlace": 1}, "features": ["world", "assets"]});
                        let (code, v) = post(&base, "/gate/begin", b);
                        assert_eq!(code, 200, "{v}");
                        session = v["session"].as_str().unwrap().to_string();
                        post(&base, "/gate/scripts", json!({"session": session, "scripts": [], "initialDone": true}));
                        continue;
                    }
                }
                if out["world"]["kind"] == "apply" && std::mem::take(&mut place.lock().unwrap().lose_apply) {
                    let hooks = std::mem::take(&mut place.lock().unwrap().before_apply);
                    for h in hooks {
                        h(&mut place.lock().unwrap());
                    }
                    session = connect_base(&base, attrs.as_ref().unwrap(), "PC-A", SHARED_FEATURES);
                    continue;
                }
                let results: Vec<Value> = match out.get("world") {
                    Some(w) => world_job(&base, &session, job, w, &place, attrs.as_ref()),
                    None if place.lock().unwrap().report => {
                        let ops = out["ops"].as_array().unwrap().clone();
                        place.lock().unwrap().apply_push(&base, &session, job, &ops)
                    }
                    None => out["ops"].as_array().unwrap().iter().map(|_| json!({"ok": true})).collect(),
                };
                if out.get("world").is_none() {
                    let mut p = place.lock().unwrap();
                    for h in std::mem::take(&mut p.after_push) {
                        h(&mut p);
                    }
                }
                post_report(&base, &session, &place);
                post(&base, "/gate/applied", json!({"session": session, "job": job, "results": results}));
            }
        });
        Plugin { stop, handle: Some(handle) }
    }
}

/// Moves the parts `model` generated.
fn shift_generated(dom: &mut WeakDom, model: Ref, by: Vector3) {
    for c in dom.get_by_ref(model).unwrap().children().to_vec() {
        if derived_root(dom, c) {
            for x in subtree(dom, c) {
                if let Some(Variant::CFrame(f)) = dom.get_by_ref_mut(x).unwrap().properties.get_mut(&ustr("CFrame")) {
                    f.position = Vector3::new(f.position.x + by.x, f.position.y + by.y, f.position.z + by.z);
                }
            }
        }
    }
}

fn part(name: &str, pos: [f32; 3], color: [u8; 3]) -> InstanceBuilder {
    InstanceBuilder::new("Part")
        .with_name(name)
        .with_property("Anchored", true)
        .with_property("Size", Vector3::new(4.0, 1.0, 4.0))
        .with_property("CFrame", CFrame::new(Vector3::new(pos[0], pos[1], pos[2]), Matrix3::identity()))
        .with_property("Color", Color3uint8::new(color[0], color[1], color[2]))
        .with_property("Material", Enum::from_u32(256))
}

/// Builds Workspace.Plinth: a base, a top welded to it, and a step (last, so an insert of it
/// lands back in its place).
fn build_plinth(p: &mut Place) {
    let ws = p.at("Workspace");
    let model = p.dom.insert(ws, InstanceBuilder::new("Model").with_name("Plinth"));
    let base = p.dom.insert(model, part("Base", [0.0, 0.5, 0.0], [120, 120, 120]).with_property("Attributes", Attributes::new().with("label", "plinth")));
    let top = p.dom.insert(model, part("Top", [0.0, 1.5, 0.0], [200, 180, 40]).with_property("Tags", Tags::from(vec!["Shiny".to_string()])));
    p.dom.insert(base, InstanceBuilder::new("WeldConstraint").with_name("Weld").with_property("Part0", base).with_property("Part1", top));
    p.dom.insert(model, part("Step", [3.0, 0.25, 0.0], [90, 90, 90]));
    p.dom.get_by_ref_mut(model).unwrap().properties.insert(ustr("PrimaryPart"), Variant::Ref(base));
}

fn units(v: &Value) -> &Vec<Value> {
    v["units"].as_array().unwrap_or_else(|| panic!("no units in {v}"))
}

#[test]
fn a_unit_built_in_a_copy_reaches_git_in_words_and_pushes_back_byte_equal() {
    let home = temp_home("flow");
    let (wt, project) = worktree(&home, "wt");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt));
    register(&c, "b", None);
    let r = start(&home, &project);
    let place_a = Arc::new(Mutex::new(Place::new()));
    build_plinth(&mut place_a.lock().unwrap());
    let _pa = Plugin::run(&r.base, &connect(&r, "a", &["test", "world"]), place_a.clone());

    // nothing declared yet
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate world add"), "{v}");
    // add: marks, gives ids, pulls; the file holds exactly what the copy serialized
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((v["unit"]["id"].as_str(), v["unit"]["class"].as_str(), v["copy"].as_str()), (Some("plinth"), Some("Model"), Some("a")), "{v}");
    assert_eq!((units(&v)[0]["state"].as_str(), units(&v)[0]["idsSet"].as_u64()), (Some("pulled"), Some(5)), "{v}");
    let file = wt.join("world/units/plinth.rbxm");
    let v1 = std::fs::read(&file).unwrap();
    assert_eq!(v1, place_a.lock().unwrap().unit_bytes("plinth"), "the file isn't what the copy wrote");
    let decl = std::fs::read_to_string(wt.join("world/units.json")).unwrap();
    assert!(decl.contains(r#""id":"plinth""#) && decl.contains(r#""path":"Workspace.Plinth""#), "{decl}");
    let ga = std::fs::read_to_string(wt.join(".gitattributes")).unwrap();
    assert!(ga.contains("world/**/*.rbxm -text diff=gate-world -merge"), "{ga}");
    assert!(git(&wt, &["config", "--get", "diff.gate-world.textconv"]).contains("textconv"));
    // pulling again changes nothing
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("unchanged")), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "status"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("clean")), "{v}");

    // commit: git keeps the bytes exactly, even with autocrlf on
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "plinth v1"]);
    assert_eq!(git_bytes(&wt, &["cat-file", "-p", "HEAD:world/units/plinth.rbxm"]), v1);
    let shown = git(&wt, &["show", "HEAD", "--", "world/units/plinth.rbxm"]);
    assert!(shown.contains("+Plinth.Top  [Part]  id "), "textconv didn't run: {shown}");

    // build more in the copy: move the top, recolour the base, add a lamp, remove the step
    {
        let mut p = place_a.lock().unwrap();
        p.set("Workspace.Plinth.Top", "CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 3.5, 0.0), Matrix3::identity())));
        p.set("Workspace.Plinth.Base", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
        let model = p.at("Workspace.Plinth");
        p.dom.insert(model, part("Lamp", [0.0, 5.0, 0.0], [255, 255, 200]));
        let step = p.at("Workspace.Plinth.Step");
        p.dom.destroy(step);
    }
    let (code, v, _) = cli(&r, &wt, &["world", "status"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("editedInCopy")), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "plinth"]);
    assert_eq!(code, 0, "{v}");
    let u = &units(&v)[0];
    assert_eq!((u["state"].as_str(), u["idsSet"].as_u64()), (Some("pulled"), Some(1)), "{v}");
    let words = u["changes"].to_string();
    assert!(words.contains("Plinth.Top: CFrame moved 2 studs"), "{words}");
    assert!(words.contains("Plinth.Base: Color RGB(120, 120, 120) -> RGB(10, 20, 30)"), "{words}");
    assert!(words.contains("Plinth.Lamp [Part]: added") && words.contains("Plinth.Step [Part]: removed"), "{words}");
    let v2 = std::fs::read(&file).unwrap();
    assert_eq!(v2, place_a.lock().unwrap().unit_bytes("plinth"));
    // git diff reads in words
    let diff = git(&wt, &["diff", "--", "world/units/plinth.rbxm"]);
    assert!(diff.contains("-  CFrame = pos (0, 1.5, 0) rot identity") && diff.contains("+  CFrame = pos (0, 3.5, 0) rot identity"), "{diff}");
    assert!(diff.contains("+Plinth.Lamp  [Part]") && diff.contains("-Plinth.Step  [Part]"), "{diff}");
    git(&wt, &["commit", "-qam", "plinth v2"]);
    assert_eq!(git_bytes(&wt, &["cat-file", "-p", "HEAD:world/units/plinth.rbxm"]), v2);

    // a fresh copy made from main: push inserts the unit, byte-equal; the next push is a no-op
    let place_b = Arc::new(Mutex::new(Place::new()));
    let _pb = Plugin::run(&r.base, &connect(&r, "b", &["world"]), place_b.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b", "--dry-run"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("planned")), "{v}");
    assert!(place_b.lock().unwrap().unit_root("plinth").is_empty(), "a dry run changed the copy");
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!(code, 0, "{v}");
    // the whole-unit insert counts as one applied write (live W4a test: it said 0)
    assert_eq!((units(&v)[0]["state"].as_str(), units(&v)[0]["exact"].as_bool(), units(&v)[0]["applied"].as_u64()), (Some("pushed"), Some(true), Some(1)), "{v}");
    assert_eq!(place_b.lock().unwrap().unit_bytes("plinth"), v2, "the pushed unit doesn't serialize to the committed blob");
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, units(&v)[0]["state"].as_str(), units(&v)[0]["ops"].as_u64()), (0, Some("unchanged"), Some(0)), "{v}");

    // back to v1 in the worktree: ops (an assembly move, a colour, an insert, a delete) make
    // copy b serialize to v1 exactly
    git(&wt, &["checkout", "HEAD~1", "--", "world/units/plinth.rbxm"]);
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b", "--dry-run"]);
    assert_eq!(code, 0, "{v}");
    let plan = units(&v)[0]["plan"].to_string();
    assert!(plan.contains("insert Plinth.Step [Part]") && plan.contains("delete Plinth.Lamp [Part]") && plan.contains(".CFrame") && plan.contains(".Color"), "{plan}");
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!(code, 0, "{v}");
    let u = &units(&v)[0];
    assert_eq!((u["state"].as_str(), u["exact"].as_bool(), u["applied"].as_u64(), u["replacedWhole"].as_bool()), (Some("pushed"), Some(true), Some(4), Some(false)), "{v}");
    assert_eq!(place_b.lock().unwrap().unit_bytes("plinth"), v1);
    {
        // the weld still joins base and top
        let p = place_b.lock().unwrap();
        let weld = p.dom.get_by_ref(p.at("Workspace.Plinth.Base.Weld")).unwrap();
        assert_eq!((weld.properties.get(&ustr("Part0")), weld.properties.get(&ustr("Part1"))), (Some(&Variant::Ref(p.at("Workspace.Plinth.Base"))), Some(&Variant::Ref(p.at("Workspace.Plinth.Top")))));
    }
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("unchanged")), "{v}");

    // an edit made in copy b since the push: refused (exit 2) unless --force
    place_b.lock().unwrap().set("Workspace.Plinth.Base", "Anchored", Variant::Bool(false));
    git(&wt, &["checkout", "HEAD", "--", "world/units/plinth.rbxm"]);
    let (code, v, _) = cli(&r, &wt, &["world", "status", "--copy", "b"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("editedInCopy")), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(units(&v)[0]["changes"].to_string().contains("Anchored true -> false"), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b", "--force"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pushed")), "{v}");
    assert_eq!(place_b.lock().unwrap().unit_bytes("plinth"), v2);
    // a part added in copy b has no GateId, so the push replaces the unit whole: one applied write
    {
        let mut p = place_b.lock().unwrap();
        let plinth = p.at("Workspace.Plinth");
        p.dom.insert(plinth, part("Extra", [6.0, 0.5, 0.0], [1, 2, 3]));
    }
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b", "--force"]);
    let u = &units(&v)[0];
    assert_eq!(code, 0, "{v}");
    assert!(u["whole"].is_string(), "{v}");
    assert_eq!((u["state"].as_str(), u["exact"].as_bool(), u["replacedWhole"].as_bool(), u["applied"].as_u64()), (Some("pushed"), Some(true), Some(true), Some(1)), "{v}");
    assert_eq!(place_b.lock().unwrap().unit_bytes("plinth"), v2);

    // diff of two files: read-only, in words
    let (code, v, _) = cli(&r, &wt, &["world", "diff", "world/units/plinth.rbxm", "world/units/plinth.rbxm"]);
    assert_eq!((code, v["changes"].as_array().map(Vec::len)), (0, Some(0)), "{v}");
}

#[test]
fn world_jobs_go_only_into_copies_with_a_world_plugin() {
    let home = temp_home("refuse");
    let (wt, project) = worktree(&home, "wt");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "old", Some(&wt));
    let r = start(&home, &project);
    // the shared place: no copy named
    let (code, v) = post(&r.base, "/gate/world", json!({"kind": "read", "units": []}));
    assert_eq!(code, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("copies only"), "{v}");
    // a test place
    let (code, v) = post(&r.base, "/gate/world", json!({"copy": "test-3", "kind": "read", "units": []}));
    assert_eq!(code, 409, "{v}");
    // gate land's shared jobs: a place with shared, never a copy, never a pull
    for bad in [
        json!({"copy": "old", "shared": true, "kind": "read", "units": []}),
        json!({"copy": "old", "place": 1, "shared": true, "kind": "read", "units": []}),
        json!({"place": 1, "kind": "read", "units": []}),
        json!({"place": 1, "shared": true, "kind": "pull", "units": []}),
    ] {
        let (code, v) = post(&r.base, "/gate/world", bad.clone());
        assert_eq!(code, 400, "{bad}: {v}");
    }
    // the real place's Studio with a plugin that can't land units
    let (code, v) = post(&r.base, "/gate/begin", json!({"protocol": gate::PROTOCOL, "placeId": 1, "placeName": "Shared", "userId": 7, "client": "studio", "features": ["test", "world"]}));
    assert_eq!(code, 200, "{v}");
    let s = v["session"].as_str().unwrap().to_string();
    post(&r.base, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
    let (code, v) = post(&r.base, "/gate/world", json!({"place": 1, "shared": true, "kind": "read", "units": []}));
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("can't land world units"), "{v}");
    // a copy whose plugin predates world
    let place = Arc::new(Mutex::new(Place::new()));
    let _p = Plugin::run(&r.base, &connect(&r, "old", &["test"]), place);
    std::fs::create_dir_all(wt.join("world")).unwrap();
    std::fs::write(wt.join("world/units.json"), r#"[{"id":"x","path":"Workspace.X","class":"Model"}]"#).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "push"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate plugin install"), "{v}");
    // --from shared names its units (it serializes in a person's Studio), and --from is copy|shared
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "--from", "shared"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("takes the unit ids"), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "--from", "elsewhere"]);
    assert!(code == 1 && v["error"].as_str().unwrap().contains("\"copy\" or \"shared\""), "{v}");
    // outside any copy's worktree, the error says how to get a copy
    let (code, v, _) = cli(&r, &home, &["world", "push", "--project", &project.to_string_lossy()]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate copy new"), "{v}");
    // a project without a world says how to add one
    let other = wt.join("other.project.json");
    std::fs::write(&other, r#"{"name":"o","tree":{"$className":"DataModel"}}"#).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "status", "--project", "other.project.json"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains(r#""gate": {"world": "world"}"#), "{v}");
}

#[test]
fn a_refused_pull_leaves_the_stamp_so_the_next_push_still_refuses() {
    let home = temp_home("stamp");
    let (wt, _project) = worktree(&home, "wt");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt));
    let r = start(&home, &wt.join("default.project.json"));
    let place = Arc::new(Mutex::new(Place::new()));
    build_plinth(&mut place.lock().unwrap());
    let _p = Plugin::run(&r.base, &connect(&r, "a", &["world"]), place.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!(code, 0, "{v}");
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "plinth"]);
    // in the copy: an edit, and Step duplicated beside itself (Ctrl+D: same GateId, parent, name)
    {
        let mut p = place.lock().unwrap();
        p.set("Workspace.Plinth.Base", "Anchored", Variant::Bool(false));
        let step = p.at("Workspace.Plinth.Step");
        let s = p.dom.get_by_ref(step).unwrap();
        let b = InstanceBuilder::new(s.class).with_name(s.name.clone()).with_properties(s.properties.iter().map(|(k, v)| (*k, v.clone())));
        let model = p.at("Workspace.Plinth");
        p.dom.insert(model, b);
    }
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    // nothing reached the worktree, and the copy's edits aren't blessed: push refuses them
    assert_eq!(git(&wt, &["status", "--porcelain"]), "");
    let (code, v, _) = cli(&r, &wt, &["world", "push"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(!place.lock().unwrap().unit_root("plinth").is_empty());
}

/// A plugin with `stampAfter`: a pull stamps the copy only once the CLI has written the files, so
/// a pull that wrote nothing (a unit failed) leaves the stamp as it was and the copy's edits still
/// read as made in the copy; a pull that wrote stamps what the copy holds.
#[test]
fn a_pull_stamps_the_copy_only_after_the_files_are_written() {
    let home = temp_home("stampafter");
    let (wt, _project) = worktree(&home, "wt");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt));
    let r = start(&home, &wt.join("default.project.json"));
    let place = Arc::new(Mutex::new(Place::new()));
    build_plinth(&mut place.lock().unwrap());
    place.lock().unwrap().stamp_after = true;
    let _p = Plugin::run(&r.base, &connect(&r, "a", &["world", "stampAfter"]), place.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!(code, 0, "{v}");
    let added = place.lock().unwrap().stamps.get("plinth").cloned();
    assert!(added.as_deref().is_some_and(|s| fingerprint(&std::fs::read(wt.join("world/units/plinth.rbxm")).unwrap()) == s), "stamped with what was written: {added:?}");
    // an edit, and a pull whose serialization doesn't read: nothing written, the stamp stays
    place.lock().unwrap().set("Workspace.Plinth.Base", "Anchored", Variant::Bool(false));
    place.lock().unwrap().garble.insert("plinth".into());
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (1, Some("failed")), "{v}");
    assert_eq!(place.lock().unwrap().stamps.get("plinth"), added.as_ref(), "a pull that wrote nothing leaves the stamp");
    // the pull that writes: stamped after
    place.lock().unwrap().garble.clear();
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    let now = place.lock().unwrap().stamps.get("plinth").cloned();
    assert!(now != added && now.as_deref().is_some_and(|s| fingerprint(&std::fs::read(wt.join("world/units/plinth.rbxm")).unwrap()) == s), "{now:?}");
}

/// Scripts inside a unit (design world.md section 9, roadmap D4 (a)): one the project also
/// delivers as code at the same path is refused at add and pull, nothing of the unit written and
/// the copy's stamp left as it was (so a push after it still refuses the copy's edits); one the
/// project doesn't deliver is warned about (it would land without code provenance).
#[test]
fn world_pull_refuses_script_the_project_maps() {
    let home = temp_home("unit-scripts");
    let (wt, project) = worktree(&home, "wt");
    // the project delivers plinthcode/ at `code_at` (inside the unit Workspace.Plinth, or not)
    let map = |code_at: &str| {
        let tree = match code_at {
            "unit" => r#""ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}},"Workspace":{"$className":"Workspace","Plinth":{"$className":"Model","Code":{"$path":"plinthcode"}}}"#,
            _ => r#""ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"},"PlinthCode":{"$path":"plinthcode"}}"#,
        };
        std::fs::write(&project, format!(r#"{{"name":"t","servePlaceIds":[1],"gate":{{"world":"world"}},"tree":{{"$className":"DataModel",{tree}}}}}"#)).unwrap();
        git(&wt, &["add", "-A"]);
        git(&wt, &["commit", "-q", "-m", code_at]);
    };
    std::fs::create_dir_all(wt.join("plinthcode")).unwrap();
    std::fs::write(wt.join("plinthcode/Door.server.luau"), "print('door')\n").unwrap();
    map("unit");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt));
    let r = start(&home, &project);
    let place = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = place.lock().unwrap();
        build_plinth(&mut p);
        let model = p.at("Workspace.Plinth");
        let code = p.dom.insert(model, InstanceBuilder::new("Folder").with_name("Code"));
        p.dom.insert(code, InstanceBuilder::new("Script").with_name("Door").with_property("Source", "print('door')\n"));
        // a script of the unit's own, which the project doesn't deliver
        let base = p.at("Workspace.Plinth.Base");
        p.dom.insert(base, InstanceBuilder::new("Script").with_name("Glow").with_property("Source", "print('glow')"));
    }
    let _p = Plugin::run(&r.base, &connect(&r, "a", &["world"]), place.clone());

    // add: refused, nothing declared or written; the remedy is to part mapping and unit
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    let refused = units(&v)[0]["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{v}");
    assert_eq!((refused[0]["path"].as_str(), refused[0]["file"].as_str(), refused[0]["class"].as_str()), (Some("Workspace.Plinth.Code.Door"), Some("plinthcode/Door.server.luau"), Some("Script")), "{v}");
    assert!(refused[0]["why"].as_str().unwrap().contains("code belongs to the project"), "{v}");
    let error = units(&v)[0]["error"].as_str().unwrap();
    assert!(error.contains("move the project's mapping out of the unit's path") && !error.contains("delete them from the unit"), "{v}");
    assert!(!wt.join("world/units.json").exists() && !wt.join("world/units/plinth.rbxm").exists(), "{v}");

    // the mapping moved out of the unit: declared and pulled, Door and Glow both warned about
    map("elsewhere");
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!(code, 0, "{v}");
    let warned: Vec<&str> = v["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|w| w.starts_with("plinth: 2 script(s)")).collect();
    assert_eq!(warned.len(), 1, "{v}");
    assert!(warned[0].contains("Workspace.Plinth.Code.Door [Script]") && warned[0].contains("Workspace.Plinth.Base.Glow [Script]") && warned[0].contains("without code provenance"), "{v}");
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "plinth"]);

    // mapped into the unit again, and an edit in the copy: pull refuses and writes nothing ...
    map("unit");
    place.lock().unwrap().set("Workspace.Plinth.Base", "Anchored", Variant::Bool(false));
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    assert_eq!((units(&v)[0]["refused"][0]["path"].as_str(), units(&v)[0]["refused"][0]["class"].as_str()), (Some("Workspace.Plinth.Code.Door"), Some("Script")), "{v}");
    assert_eq!(git(&wt, &["status", "--porcelain"]), "", "{v}");
    // ... and leaves the copy's stamp: the edit isn't blessed, so a push still refuses to drop it
    let (code, v, _) = cli(&r, &wt, &["world", "push"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    let p = place.lock().unwrap();
    assert_eq!(p.dom.get_by_ref(p.at("Workspace.Plinth.Base")).unwrap().properties.get(&ustr("Anchored")), Some(&Variant::Bool(false)), "the push dropped the copy's edit");
}

#[test]
fn a_pull_with_a_failed_unit_writes_nothing_and_a_quiet_pull_keeps_units_json() {
    let home = temp_home("pullfail");
    let (wt, _project) = worktree(&home, "wt");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt));
    let r = start(&home, &wt.join("default.project.json"));
    let place = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = place.lock().unwrap();
        build_plinth(&mut p);
        let ws = p.at("Workspace");
        let model = p.dom.insert(ws, InstanceBuilder::new("Model").with_name("Crate"));
        p.dom.insert(model, part("Lid", [9.0, 1.0, 0.0], [150, 100, 50]));
    }
    let _p = Plugin::run(&r.base, &connect(&r, "a", &["world"]), place.clone());
    for path in ["Workspace.Plinth", "Workspace.Crate"] {
        let (code, v, _) = cli(&r, &wt, &["world", "add", path]);
        assert_eq!(code, 0, "{v}");
    }
    // units.json in a person's order (not gate's sorted one)
    let units_file = wt.join("world").join("units.json");
    let mut list: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&units_file).unwrap()).unwrap();
    assert_eq!(list.len(), 2);
    list.reverse();
    let reordered = format!("[
{}
]
", list.iter().map(|u| format!("  {u}")).collect::<Vec<_>>().join(",
"));
    std::fs::write(&units_file, &reordered).unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "units"]);
    // a pull with nothing changed in the copy touches nothing, units.json's order included
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(git(&wt, &["status", "--porcelain"]), "", "{v}");
    // an edit to the plinth, and the crate's serialization arrives unreadable: nothing is written
    place.lock().unwrap().set("Workspace.Plinth.Base", "Anchored", Variant::Bool(false));
    place.lock().unwrap().garble.insert("crate".into());
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!(code, 1, "{v}");
    let state = |id: &str| units(&v).iter().find(|u| u["id"] == id).unwrap()["state"].as_str().unwrap().to_string();
    assert_eq!((state("plinth"), state("crate")), ("notWritten".into(), "failed".into()), "{v}");
    assert_eq!(git(&wt, &["status", "--porcelain"]), "", "{v}");
    // once it reads, the edit arrives
    place.lock().unwrap().garble.clear();
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(state_of(&v, "plinth"), "pulled");
    assert_eq!(git(&wt, &["status", "--porcelain", "--", "world/units.json"]), "", "units.json keeps its order");
}

fn state_of(v: &Value, id: &str) -> String {
    units(v).iter().find(|u| u["id"] == id).unwrap()["state"].as_str().unwrap().to_string()
}

#[test]
fn textconv_never_makes_git_die_and_units_json_ids_are_checked() {
    let home = temp_home("textconv");
    let (wt, _project) = worktree(&home, "wt");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt));
    let r = start(&home, &wt.join("default.project.json"));
    let place = Arc::new(Mutex::new(Place::new()));
    build_plinth(&mut place.lock().unwrap());
    let _p = Plugin::run(&r.base, &connect(&r, "a", &["world"]), place.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!(code, 0, "{v}");
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "plinth"]);
    // a unit file gate can't read (cut short): git diff, log -p and show still work
    let file = wt.join("world/units/plinth.rbxm");
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
    let diff = git(&wt, &["diff", "--", "world/units/plinth.rbxm"]);
    assert!(diff.contains("not a unit gate can read"), "{diff}");
    git(&wt, &["commit", "-qam", "cut"]);
    git(&wt, &["log", "-p", "-2"]);
    // the gate the config names is gone (a deleted worktree build): git still shows the change
    let key = "diff.gate-world.textconv";
    let cmd = git(&wt, &["config", "--get", key]).trim().to_string();
    let exe = gate::server::canonical(Path::new(env!("CARGO_BIN_EXE_gate"))).unwrap().to_string_lossy().replace('\\', "/");
    let dead = if cmd.contains(&exe) { cmd.replace(&exe, "C:/nowhere/gate-gone.exe") } else { cmd.replace("gate world textconv", "gate-gone world textconv") };
    assert_ne!(dead, cmd, "{cmd}");
    git(&wt, &["config", key, &dead]);
    let shown = git(&wt, &["show", "HEAD", "--", "world/units/plinth.rbxm"]);
    assert!(shown.contains("unavailable") || shown.contains("not a unit gate can read"), "{shown}");
    // a hand-edited units.json id that would name a file outside units/
    std::fs::write(wt.join("world/units.json"), r#"[{"id":"../x","path":"Workspace.X","class":"Model"}]"#).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "status"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("can't be a unit id"), "{v}");
}

// ---------------------------------------------------------------------------------------------
// owned units landed into the shared place (W4a)

/// A repo on branch `main` whose project lands into place 1 and has a world folder.
fn land_repo(home: &Path, name: &str) -> (PathBuf, PathBuf) {
    let wt = home.join(name);
    std::fs::create_dir_all(wt.join("out")).unwrap();
    git(&wt, &["init", "-q", "-b", "main"]);
    set_test_config(&wt, "false");
    std::fs::write(
        wt.join("default.project.json"),
        r#"{"name":"t","servePlaceIds":[1],"gate":{"world":"world"},"tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}}}}"#,
    )
    .unwrap();
    std::fs::write(wt.join("out/A.luau"), "return 'a'\n").unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "init"]);
    let top = gate::copies::worktree_of(&wt).0.unwrap();
    let project = top.join("default.project.json");
    (top, project)
}

/// `ReplicatedStorage.Generators.Shelf`, the generator module the shelf's `Generator` names.
fn add_generator(p: &mut Place) -> Ref {
    let root = p.dom.root_ref();
    let rs = match child_named(&p.dom, root, "ReplicatedStorage") {
        Some(r) => r,
        None => p.dom.insert(root, InstanceBuilder::new("Folder").with_name("ReplicatedStorage")),
    };
    let gens = match child_named(&p.dom, rs, "Generators") {
        Some(r) => r,
        None => p.dom.insert(rs, InstanceBuilder::new("Folder").with_name("Generators")),
    };
    p.dom.insert(gens, InstanceBuilder::new("ModuleScript").with_name("Shelf"))
}

/// Workspace.Shelf: a ProceduralModel whose generator lives outside it, three generated boards
/// (derived) and a sign of its own.
fn build_shelf(p: &mut Place, generator: Ref) {
    let ws = p.at("Workspace");
    let model = p.dom.insert(ws, InstanceBuilder::new("ProceduralModel").with_name("Shelf").with_property("Generator", generator));
    let generated = p.dom.insert(model, InstanceBuilder::new("GeneratedFolder").with_name("Generated"));
    for i in 0..3 {
        p.dom.insert(generated, part(&format!("Board{i}"), [0.0, i as f32, 0.0], [140, 100, 60]));
    }
    p.dom.insert(model, part("Sign", [0.0, 4.0, 0.0], [200, 0, 0]));
}

const SHARED_FEATURES: &[&str] = &["test", "world", "worldLand", "regen", "terrain", "terrainLand", "terrainMerge", "liveRead", "pullShared"];

/// The shared place's Studio on `r`'s serve (place 1, a Roblox user, a plugin that lands).
fn connect_place(r: &Running, attrs: &Attrs, machine: &str) -> String {
    connect_place_with(r, attrs, machine, SHARED_FEATURES)
}

fn connect_place_with(r: &Running, attrs: &Attrs, machine: &str, features: &[&str]) -> String {
    connect_base(&r.base, attrs, machine, features)
}

fn connect_base(base: &str, attrs: &Attrs, machine: &str, features: &[&str]) -> String {
    let ga = json!(attrs.lock().unwrap().clone());
    let b = json!({"protocol": gate::PROTOCOL, "placeId": 1, "placeName": "Shared", "userId": 7, "client": format!("studio-{machine}"), "features": features, "gateAttrs": ga});
    let (code, v) = post(base, "/gate/begin", b);
    assert_eq!(code, 200, "{v}");
    let s = v["session"].as_str().unwrap().to_string();
    let (code, v) = post(base, "/gate/scripts", json!({"session": s, "scripts": [], "initialDone": true}));
    assert_eq!(code, 200, "{v}");
    s
}

fn land(r: &Running, repo: &Path, machine: &str, args: &[&str]) -> (i32, Value, String) {
    let mut a = vec!["land"];
    a.extend(args);
    cli_env(r, repo, &a, &[("GATE_LAND_SETTLE_MS", "0"), ("GATE_LAND_REGEN_WAIT_MS", "0"), ("GATE_MACHINE", machine)])
}

fn world_units(v: &Value) -> &Vec<Value> {
    v["world"]["units"].as_array().unwrap_or_else(|| panic!("no world.units in {v}"))
}

fn ref_prop(p: &Place, path: &str, prop: &str) -> Ref {
    ref_of(&p.dom, p.at(path), prop)
}

fn p_at(p: &Mutex<Place>, path: &str) -> Ref {
    p.lock().unwrap().at(path)
}

fn record(attrs: &Attrs) -> Value {
    let a = attrs.lock().unwrap();
    let (_, text) = a.iter().find(|(k, _)| k.starts_with("GateLanded_")).expect("no landed record");
    serde_json::from_str(text).unwrap()
}

/// In the copy: change the sign, pull, commit.
fn sign_change(r: &Running, repo: &Path, copy: &Mutex<Place>, color: [u8; 3]) {
    copy.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(color[0], color[1], color[2])));
    let (code, v, _) = cli(r, repo, &["world", "pull", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    git(repo, &["commit", "-qam", &format!("sign {color:?}")]);
}

fn sign_color(p: &Mutex<Place>) -> Variant {
    let p = p.lock().unwrap();
    p.dom.get_by_ref(p.at("Workspace.Shelf.Sign")).unwrap().properties.get(&ustr("Color")).cloned().unwrap()
}

/// The shelf built in a copy, added as an owned unit and committed to main.
fn owned_shelf(home: &Path) -> (PathBuf, Running, Arc<Mutex<Place>>, Plugin) {
    owned_shelf_with(home, &["world"])
}

/// [`owned_shelf`], the copy's plugin saying `features`.
fn owned_shelf_with(home: &Path, features: &[&str]) -> (PathBuf, Running, Arc<Mutex<Place>>, Plugin) {
    let (repo, project) = land_repo(home, "repo");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let r = start(home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = copy.lock().unwrap();
        let g = add_generator(&mut p);
        build_shelf(&mut p, g);
    }
    let pa = Plugin::run(&r.base, &connect(&r, "a", features), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Shelf", "--owned"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "shelf"]);
    (repo, r, copy, pa)
}

#[test]
fn owned_units_land_whole_into_the_shared_place_and_a_persons_edit_is_refused() {
    let home = temp_home("land");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let decl = std::fs::read_to_string(repo.join("world/units.json")).unwrap();
    assert!(decl.contains(r#""owned":true"#), "{decl}");
    // the pull recorded the reference out of the unit (it serializes as nil)
    let refs = std::fs::read_to_string(repo.join("world/units/shelf.refs.json")).unwrap();
    assert!(refs.contains(r#""property":"Generator""#) && refs.contains(r#""target":"ReplicatedStorage.Generators.Shelf""#), "{refs}");
    // the generated boards stay in the bytes, without ids, shown collapsed
    let (code, v, _) = cli(&r, &repo, &["world", "status"]);
    assert_eq!(code, 0, "{v}");
    let u = &units(&v)[0];
    assert_eq!((u["state"].as_str(), u["owned"].as_bool(), u["file"]["derived"].as_u64()), (Some("clean"), Some(true), Some(4)), "{v}");
    assert_eq!(u["refs"][0]["property"], "Generator", "{v}");
    let (code, v, _) = cli(&r, &repo, &["world", "diff"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((units(&v)[0]["owned"].as_bool(), units(&v)[0]["refs"][0]["target"].as_str()), (Some(true), Some("ReplicatedStorage.Generators.Shelf")), "{v}");
    let shown = git(&repo, &["show", "HEAD", "--", "world/units/shelf.rbxm"]);
    assert!(shown.contains("derived: 4 instances") && !shown.contains("Board1"), "{shown}");

    // the shared place has the generator but no shelf yet
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());

    // a dry run plans the insert and writes nothing
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init", "--dry-run"]);
    assert_eq!((code, world_units(&v)[0]["action"].as_str(), v["state"].as_str()), (0, Some("insert"), Some("planned")), "{v}");
    assert!(shared.lock().unwrap().unit_root("shelf").is_empty());
    assert!(attrs.lock().unwrap().keys().all(|k| !k.starts_with("GateLanded_") && !k.starts_with("GateLandLease_")), "a dry run wrote the record or kept the lease: {:?}", attrs.lock().unwrap());
    // first land: the code, then the unit inserted from main's exact bytes, its Generator
    // pointed again, its stamp in the record
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, v["state"].as_str(), v["codeAlreadyLanded"].as_bool()), (0, Some("done"), Some(false)), "{v}");
    assert_eq!(world_units(&v)[0]["state"], "inserted", "{v}");
    let blob = git_bytes(&repo, &["cat-file", "-p", "HEAD:world/units/shelf.rbxm"]);
    assert_eq!(shared.lock().unwrap().unit_bytes("shelf"), blob, "the landed unit isn't main's file");
    {
        let p = shared.lock().unwrap();
        assert_eq!(ref_prop(&p, "Workspace.Shelf", "Generator"), p.at("ReplicatedStorage.Generators.Shelf"));
    }
    let rec = record(&attrs);
    let main = git(&repo, &["rev-parse", "main"]).trim().to_string();
    assert_eq!((rec["sha"].as_str(), rec["world"]["units"]["shelf"]["path"].as_str()), (Some(main.as_str()), Some("Workspace.Shelf")), "{rec}");
    // an unchanged blob is a no-op
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");

    // Studio regenerating the boards in the shared place isn't a person's edit
    {
        let mut p = shared.lock().unwrap();
        let g = p.at("Workspace.Shelf.Generated");
        p.dom.insert(g, part("Board3", [0.0, 3.0, 0.0], [140, 100, 60]));
    }
    sign_change(&r, &repo, &copy, [0, 200, 0]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(0, 200, 0)));

    // a person's edit in the shared place on another property: merged, the code lands too
    shared.lock().unwrap().set("Workspace.Shelf.Sign", "Anchored", Variant::Bool(false));
    std::fs::write(repo.join("out/A.luau"), "return 'b'
").unwrap();
    git(&repo, &["commit", "-qam", "code b"]);
    sign_change(&r, &repo, &copy, [0, 0, 200]);
    let main = git(&repo, &["rev-parse", "main"]).trim().to_string();
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str(), v["landed"].as_str()), (0, Some("merged"), Some(main.as_str())), "{v}");
    assert!(world_units(&v)[0]["kept"].to_string().contains("Anchored true -> false"), "{v}");
    assert!(v["warnings"].to_string().contains("1 live edit(s) your copy didn't have"), "{v}");
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(0, 0, 200)));
    {
        let p = shared.lock().unwrap();
        assert_eq!(p.dom.get_by_ref(p.at("Workspace.Shelf.Sign")).unwrap().properties.get(&ustr("Anchored")), Some(&Variant::Bool(false)), "the person's edit was lost");
    }

    // the same property changed live and in main: the whole land is refused, code included,
    // with three values
    shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(1, 1, 1)));
    std::fs::write(repo.join("out/A.luau"), "return 'c'
").unwrap();
    git(&repo, &["commit", "-qam", "code c"]);
    sign_change(&r, &repo, &copy, [2, 2, 2]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("nothing written (code included)"), "{v}");
    assert!(v.get("job").is_none_or(Value::is_null), "the code was pushed: {v}");
    assert_eq!(record(&attrs)["sha"].as_str(), Some(main.as_str()), "the record moved");
    let u = &world_units(&v)[0];
    assert_eq!(u["state"], "refused", "{v}");
    let c = &u["conflicts"][0];
    assert_eq!((c["prop"].as_str(), c["base"].as_str(), c["ours"].as_str(), c["live"].as_str()), (Some("Color"), Some("RGB(0, 0, 200)"), Some("RGB(2, 2, 2)"), Some("RGB(1, 1, 1)")), "{v}");
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(1, 1, 1)), "a refused unit was written");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--dry-run"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("planned")), "{v}");
    // --take-ours settles that one property main's way (the person's yes)
    let gid = c["gid"].as_str().unwrap().to_string();
    let (code, v, _) = land(&r, &repo, "PC-A", &["--take-ours", "nope/x.Color"]);
    assert_eq!((code, v["state"].as_str()), (1, Some("failed")), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--take-ours", &format!("shelf/{gid}.Color")]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(2, 2, 2)));

    // --replace with the person's yes lands main's file whole over a person's edit
    shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(1, 1, 1)));
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "nope"]);
    assert_eq!((code, v["state"].as_str()), (1, Some("failed")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("units: shelf"), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "shelf"]);
    assert_eq!((code, v["codeAlreadyLanded"].as_bool(), v["state"].as_str()), (0, Some(true), Some("done")), "{v}");
    assert_eq!(v["regenerated"]["doubled"], 0, "a units-only land that wrote looks for doubled models too: {v}");
    assert_eq!((world_units(&v)[0]["state"].as_str(), world_units(&v)[0]["overEdits"].as_bool()), (Some("replaced"), Some(true)), "{v}");
    assert_eq!(shared.lock().unwrap().unit_bytes("shelf"), git_bytes(&repo, &["cat-file", "-p", "HEAD:world/units/shelf.rbxm"]));
    {
        // a replace points the reference out of the unit again too
        let p = shared.lock().unwrap();
        assert_eq!(ref_prop(&p, "Workspace.Shelf", "Generator"), p.at("ReplicatedStorage.Generators.Shelf"));
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");

    // a unit main moved: gate land doesn't move units, even with --replace
    let decl = std::fs::read_to_string(repo.join("world/units.json")).unwrap();
    std::fs::write(repo.join("world/units.json"), decl.replace("Workspace.Shelf", "Workspace.Moved")).unwrap();
    git(&repo, &["commit", "-qam", "move"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace"]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(world_units(&v)[0]["error"].as_str().unwrap().contains("doesn't move units"), "{v}");
    assert_eq!(record(&attrs)["world"]["units"]["shelf"]["path"], "Workspace.Shelf");
    git(&repo, &["revert", "--no-edit", "HEAD"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v).len()), (0, 0), "{v}");

    // a reference whose target is gone: landed, with a warning
    {
        let mut p = shared.lock().unwrap();
        let g = p.at("ReplicatedStorage.Generators.Shelf");
        p.dom.destroy(g);
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace"]);
    assert_eq!(code, 0, "{v}");
    assert!(v["warnings"].to_string().contains("ReplicatedStorage.Generators.Shelf isn't in the place"), "{v}");
    assert!(ref_prop(&shared.lock().unwrap(), "Workspace.Shelf", "Generator").is_none());

    // deleted in the shared place since it landed: refused, never brought back by itself
    {
        let mut p = shared.lock().unwrap();
        let s = p.at("Workspace.Shelf");
        p.dom.destroy(s);
    }
    sign_change(&r, &repo, &copy, [9, 9, 9]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(world_units(&v)[0]["error"].as_str().unwrap().contains("deleted in the shared place"), "{v}");

    // a copy push points the reference again too: the unit inserted into a copy that lacks it
    {
        let mut p = copy.lock().unwrap();
        let s = p.at("Workspace.Shelf");
        p.dom.destroy(s);
    }
    let (code, v, _) = cli(&r, &repo, &["world", "push", "shelf"]);
    assert_eq!(code, 0, "{v}");
    let p = copy.lock().unwrap();
    assert_eq!(ref_prop(&p, "Workspace.Shelf", "Generator"), p.at("ReplicatedStorage.Generators.Shelf"));
}

#[test]
fn world_land_dry_run_names_untested_merge_before_writing() {
    let home = temp_home("land-untested");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("inserted")), "{v}");
    assert!(!v["warnings"].to_string().contains("your copy didn't have"), "an insert keeps no live edits: {v}");
    assert!(!v["warnings"].to_string().contains("PackageLink"), "the shelf holds no package: {v}");
    let before = sign_color(&shared);

    // a person's edit live, main's change from the copy: the plan says the merge is untested
    // before anything is written
    shared.lock().unwrap().set("Workspace.Shelf.Sign", "Anchored", Variant::Bool(false));
    sign_change(&r, &repo, &copy, [0, 0, 200]);
    let (code, v, _) = land(&r, &repo, "PC-A", &["--dry-run"]);
    assert_eq!((code, v["state"].as_str(), world_units(&v)[0]["action"].as_str()), (0, Some("planned"), Some("merge")), "{v}");
    assert!(v["warnings"].to_string().contains("shelf: lands merged with 1 live edit(s) your copy didn't have"), "{v}");
    assert_eq!(sign_color(&shared), before, "a dry run wrote");

    // the real land says it once (the plan's words, not again after the write)
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(v["warnings"].to_string().matches("your copy didn't have").count(), 1, "{v}");
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(0, 0, 200)));
}

#[test]
fn world_land_warns_package_link_in_unit() {
    let home = temp_home("land-package");
    let (repo, project) = land_repo(&home, "repo");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let r = start(&home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = copy.lock().unwrap();
        let g = add_generator(&mut p);
        build_shelf(&mut p, g);
        let sign = p.at("Workspace.Shelf.Sign");
        p.dom.insert(sign, InstanceBuilder::new("PackageLink").with_name("PackageLink"));
    }
    let _pa = Plugin::run(&r.base, &connect(&r, "a", &["world"]), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Shelf", "--owned"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "shelf"]);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    // said by the plan: a dry run shows it, nothing written
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init", "--dry-run"]);
    assert_eq!((code, world_units(&v)[0]["action"].as_str()), (0, Some("insert")), "{v}");
    let w = v["warnings"].to_string();
    assert!(w.contains("shelf: holds a package (PackageLink under Shelf.Sign)") && w.contains("may not survive a land"), "{v}");
    assert!(shared.lock().unwrap().unit_root("shelf").is_empty(), "a dry run wrote");
}

#[test]
fn a_second_pc_lands_on_top_of_the_first_ones_stamp() {
    let home = temp_home("land2");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("inserted")), "{v}");

    // PC-B: its own clone, serve and Studio, in the same Team Create place
    let home_b = temp_home("land2b");
    let repo_b = home_b.join("repo");
    git(&home_b, &["clone", "-q", "-b", "main", &repo.to_string_lossy(), "repo"]);
    git(&repo_b, &["config", "core.autocrlf", "false"]);
    let repo_b = gate::server::canonical(&repo_b).unwrap();
    let rb = start(&home_b, &repo_b.join("default.project.json"));
    let _pb = Plugin::shared(&rb.base, &connect_place(&rb, &attrs, "PC-B"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&rb, &repo_b, "PC-B", &[]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "PC-B didn't see PC-A's stamp: {v}");

    // a new shelf in main, landed from PC-B: merged over PC-A's land, not a person's edit
    sign_change(&r, &repo, &copy, [0, 200, 0]);
    git(&repo_b, &["pull", "-q", "--ff-only"]);
    let (code, v, _) = land(&rb, &repo_b, "PC-B", &[]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(record(&attrs)["by"]["machine"], "PC-B");
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(0, 200, 0)));
    // and PC-A sees PC-B's
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
}

/// main's file of unit `id`, put into `p` under `parent` by hand (as a person pasting it).
fn paste(p: &mut Place, repo: &Path, id: &str, parent: &str) -> Ref {
    let bytes = git_bytes(repo, &["cat-file", "-p", &format!("HEAD:world/units/{id}.rbxm")]);
    let file: WeakDom = rbx_binary::from_reader(&bytes[..]).unwrap();
    let src = file.get_by_ref(file.root_ref()).unwrap().children()[0];
    let at = p.at(parent);
    copy_in(&file, src, &mut p.dom, at)
}

fn unit_state<'a>(v: &'a Value, id: &str) -> &'a Value {
    world_units(v).iter().find(|u| u["id"] == id).unwrap_or_else(|| panic!("no unit {id} in {v}"))
}

/// A second owned unit, Workspace.Board: an ObjectValue whose Value points into the shelf unit.
fn add_board(r: &Running, repo: &Path, copy: &Mutex<Place>) {
    {
        let mut p = copy.lock().unwrap();
        let ws = p.at("Workspace");
        let sign = p.at("Workspace.Shelf.Sign");
        let board = p.dom.insert(ws, InstanceBuilder::new("Model").with_name("Board"));
        p.dom.insert(board, InstanceBuilder::new("ObjectValue").with_name("Link").with_property("Value", sign));
        p.dom.insert(board, part("Plank", [5.0, 0.5, 0.0], [10, 10, 10]));
    }
    let (code, v, _) = cli(r, repo, &["world", "add", "Workspace.Board", "--owned"]);
    assert_eq!(code, 0, "{v}");
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "board"]);
}

fn cf_at(z: f32) -> CFrame {
    CFrame::new(Vector3::new(0.0, 0.0, z), Matrix3::identity())
}

fn prop_at(p: &Mutex<Place>, path: &str, prop: &str) -> Option<Variant> {
    let p = p.lock().unwrap();
    p.dom.get_by_ref(p.at(path)).unwrap().properties.get(&ustr(prop)).cloned()
}

fn z_of(p: &Mutex<Place>, path: &str) -> f32 {
    match prop_at(p, path, "CFrame") {
        Some(Variant::CFrame(c)) => c.position.z,
        other => panic!("{other:?}"),
    }
}

/// Studio's `Shelf:PivotTo` to `z`: the shelf's pivot, its mesh cache, its sign and its boards.
fn pivot_shelf(p: &Mutex<Place>, z: f32) {
    let mut p = p.lock().unwrap();
    let s = p.at("Workspace.Shelf");
    let old = match p.dom.get_by_ref(s).unwrap().properties.get(&ustr("WorldPivotData")) {
        Some(Variant::OptionalCFrame(Some(c))) => c.position.z,
        _ => 0.0,
    };
    p.set("Workspace.Shelf", "WorldPivotData", Variant::OptionalCFrame(Some(cf_at(z))));
    p.set("Workspace.Shelf", "ModelMeshCFrame", Variant::CFrame(cf_at(z)));
    p.set("Workspace.Shelf.Sign", "CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, 4.0, z), Matrix3::identity())));
    shift_generated(&mut p.dom, s, Vector3::new(0.0, 0.0, z - old));
}

fn pull_and_commit(r: &Running, repo: &Path, what: &str) {
    let (code, v, _) = cli(r, repo, &["world", "pull", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    git(repo, &["commit", "-qam", what]);
}

#[test]
fn a_moved_unit_lands_without_replace() {
    let home = temp_home("land-pivot");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    pivot_shelf(&copy, 1.0);
    pull_and_commit(&r, &repo, "placed");
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");
    // what a person did in the shared place since: another property, and something pointing at it
    let shelf = p_at(&shared, "Workspace.Shelf");
    {
        let mut p = shared.lock().unwrap();
        p.set("Workspace.Shelf.Sign", "Anchored", Variant::Bool(false));
        let ss = p.at("ServerStorage");
        p.dom.insert(ss, InstanceBuilder::new("ObjectValue").with_name("Pointer").with_property("Value", shelf));
    }
    pivot_shelf(&copy, 26.0);
    pull_and_commit(&r, &repo, "moved");
    let as_before = |why: &str| {
        assert_eq!((z_of(&shared, "Workspace.Shelf.Sign"), z_of(&shared, "Workspace.Shelf.Generated.Board1")), (1.0, 1.0), "{why}");
        assert_eq!(prop_at(&shared, "Workspace.Shelf", "WorldPivotData"), Some(Variant::OptionalCFrame(Some(cf_at(1.0)))), "{why}");
    };

    // a plugin that can't move what the shelf generated: refused, saying what to do
    shared.lock().unwrap().no_pivot = true;
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, v["state"].as_str(), unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused"), Some("refused")), "{v}");
    let why = unit_state(&v, "shelf")["error"].as_str().unwrap();
    assert!(why.contains("gate plugin install") && why.contains("restart its Studio") && why.contains("Shelf"), "{why}");
    as_before("refused");
    // ... one that takes over between the plan and the write: nothing of the unit is written
    {
        let mut p = shared.lock().unwrap();
        p.no_pivot = false;
        p.before_apply.push(Box::new(|p: &mut Place| p.no_pivot = true));
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("notApplied")), "{v}");
    as_before("an older plugin got the write");
    shared.lock().unwrap().no_pivot = false;

    // it lands in place, around the person's edit, with what it generated
    let (code, v, _) = land(&r, &repo, "PC-A", &["--dry-run"]);
    assert_eq!((code, unit_state(&v, "shelf")["action"].as_str()), (0, Some("merge")), "{v}");
    assert!(unit_state(&v, "shelf")["ops"].to_string().contains("move Shelf (its pivot"), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str(), u["applied"].as_u64()), (0, Some("merged"), Some(2)), "{v}");
    assert!(u["kept"].as_array().unwrap().len() == 1 && u["kept"].to_string().contains("Anchored"), "{v}");
    assert_eq!((z_of(&shared, "Workspace.Shelf.Sign"), z_of(&shared, "Workspace.Shelf.Generated.Board1")), (26.0, 26.0));
    assert_eq!(prop_at(&shared, "Workspace.Shelf", "WorldPivotData"), Some(Variant::OptionalCFrame(Some(cf_at(26.0)))));
    assert_eq!(prop_at(&shared, "Workspace.Shelf.Sign", "Anchored"), Some(Variant::Bool(false)));
    assert_eq!((p_at(&shared, "Workspace.Shelf"), prop_at(&shared, "ServerStorage.Pointer", "Value")), (shelf, Some(Variant::Ref(shelf))), "the shelf is another instance");
    // the engine's mesh cache stays as it was there (no plugin can set it): no one's edit, in the
    // next land or in a copy
    assert_eq!(prop_at(&shared, "Workspace.Shelf", "ModelMeshCFrame"), Some(Variant::CFrame(cf_at(1.0))));
    copy.lock().unwrap().set("Workspace.Shelf", "ModelMeshCFrame", Variant::CFrame(cf_at(500.0)));
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("unchanged")), "{v}");
    assert_eq!(git(&repo, &["status", "--porcelain"]).trim(), "");
    let (code, v, _) = cli(&r, &repo, &["world", "status"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("clean")), "{v}");

    // a person moved it in the shared place too: a clash, with the values
    pivot_shelf(&shared, 7.0);
    pivot_shelf(&copy, 50.0);
    pull_and_commit(&r, &repo, "moved again");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    let u = unit_state(&v, "shelf");
    assert!(u["error"].as_str().unwrap().contains("--take-ours shelf/"), "{v}");
    let cs = u["conflicts"].as_array().unwrap();
    assert_eq!(cs.len(), 2, "the pivot and the sign's CFrame, nothing else: {v}");
    let c = cs.iter().find(|c| c["prop"] == "WorldPivotData").unwrap();
    for (k, z) in [("base", "(0, 0, 26)"), ("ours", "(0, 0, 50)"), ("live", "(0, 0, 7)")] {
        assert!(c[k].as_str().unwrap().contains(z), "{c}");
    }
    assert!(c.get("needsReplace").is_none(), "{c}");
    assert_eq!((z_of(&shared, "Workspace.Shelf.Sign"), z_of(&shared, "Workspace.Shelf.Generated.Board1")), (7.0, 7.0), "the person's move was lost");
    let mut args = vec![];
    for c in cs {
        args.push("--take-ours".to_string());
        args.push(format!("shelf/{}.{}", c["gid"].as_str().unwrap(), c["prop"].as_str().unwrap()));
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &args.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!((z_of(&shared, "Workspace.Shelf.Sign"), z_of(&shared, "Workspace.Shelf.Generated.Board1")), (50.0, 50.0));

    // what still can't land in place says so, without blaming an edit
    copy.lock().unwrap().set("Workspace.Shelf", "WorldPivotData", Variant::OptionalCFrame(None));
    pull_and_commit(&r, &repo, "no pivot");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str()), (2, Some("refused")), "{v}");
    let why = u["error"].as_str().unwrap();
    assert!(why.contains("gate land --replace shelf") && why.contains("WorldPivotData") && why.contains("--take-ours can't") && why.contains("Anchored"), "{why}");
    assert!(!why.contains("clashes") && !why.contains("someone changed"), "{why}");
    let c = &u["conflicts"][0];
    assert_eq!((c["needsReplace"].as_bool(), c["base"].as_str(), c["live"].as_str()), (Some(true), Some("(as the last land left it)"), Some("(as the last land left it)")), "{c}");
}

#[test]
fn owned_units_land_one_by_one_and_references_between_them_hold() {
    let home = temp_home("land-two");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    add_board(&r, &repo, &copy);
    // the reference into the other unit is recorded by path
    let refs = std::fs::read_to_string(repo.join("world/units/board.refs.json")).unwrap();
    assert!(refs.contains(r#""property":"Value""#) && refs.contains(r#""target":"Workspace.Shelf.Sign""#), "{refs}");

    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    // both new in one land: board (first by id) points at the shelf written after it
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((unit_state(&v, "board")["state"].as_str(), unit_state(&v, "shelf")["state"].as_str()), (Some("inserted"), Some("inserted")), "{v}");
    {
        let p = shared.lock().unwrap();
        assert_eq!(ref_prop(&p, "Workspace.Board.Link", "Value"), p.at("Workspace.Shelf.Sign"), "a reference between units of one land");
    }
    assert!(!v["warnings"].to_string().contains("isn't in the place"), "{v}");

    // only the shelf changes: the board isn't landed, and its reference into the shelf holds
    // (merged in place: the sign is the same instance)
    let sign = shared.lock().unwrap().at("Workspace.Shelf.Sign");
    sign_change(&r, &repo, &copy, [0, 200, 0]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v).len(), unit_state(&v, "shelf")["state"].as_str()), (0, 1, Some("merged")), "{v}");
    assert_eq!(shared.lock().unwrap().at("Workspace.Shelf.Sign"), sign, "the sign isn't the same instance");
    {
        let p = shared.lock().unwrap();
        assert_eq!(ref_prop(&p, "Workspace.Board.Link", "Value"), p.at("Workspace.Shelf.Sign"), "the board's reference broke when the shelf was replaced");
    }
    // a person edits the board's plank on another property; main changes both units: merged
    shared.lock().unwrap().set("Workspace.Board.Plank", "Anchored", Variant::Bool(false));
    copy.lock().unwrap().set("Workspace.Board.Plank", "Color", Variant::Color3uint8(Color3uint8::new(1, 2, 3)));
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "board"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["commit", "-qam", "plank"]);
    sign_change(&r, &repo, &copy, [0, 0, 200]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((unit_state(&v, "board")["state"].as_str(), unit_state(&v, "shelf")["state"].as_str()), (Some("merged"), Some("merged")), "{v}");

    // a land that partly clashes: the plank's colour changed live and in main, the sign only in
    // main. Refused whole by default (nothing written, code included); --partial lands the shelf
    shared.lock().unwrap().set("Workspace.Board.Plank", "Color", Variant::Color3uint8(Color3uint8::new(9, 9, 9)));
    copy.lock().unwrap().set("Workspace.Board.Plank", "Color", Variant::Color3uint8(Color3uint8::new(4, 5, 6)));
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "board"]);
    assert_eq!(code, 0, "{v}");
    std::fs::write(repo.join("out/A.luau"), "return 'partial'\n").unwrap();
    git(&repo, &["commit", "-qam", "plank again"]);
    sign_change(&r, &repo, &copy, [0, 50, 0]);
    let before = record(&attrs);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    assert_eq!((unit_state(&v, "board")["state"].as_str(), unit_state(&v, "shelf")["state"].as_str()), (Some("refused"), Some("planned")), "{v}");
    assert_eq!(record(&attrs), before, "a refused land moved the record");
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(0, 0, 200)), "a refused land wrote the shelf");
    let board_stamp = before["world"]["units"]["board"].clone();
    let (code, v, _) = land(&r, &repo, "PC-A", &["--partial"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!((unit_state(&v, "board")["state"].as_str(), unit_state(&v, "shelf")["state"].as_str()), (Some("refused"), Some("merged")), "{v}");
    let rec = record(&attrs);
    let main = git(&repo, &["rev-parse", "main"]).trim().to_string();
    let shelf_blob = git(&repo, &["rev-parse", "HEAD:world/units/shelf.rbxm"]).trim().to_string();
    assert_eq!((rec["sha"].as_str(), rec["world"]["units"]["shelf"]["blob"].as_str()), (Some(main.as_str()), Some(shelf_blob.as_str())), "{rec}");
    assert_eq!(rec["world"]["units"]["board"], board_stamp, "a refused unit's stamp moved");
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(0, 50, 0)));
    {
        let p = shared.lock().unwrap();
        assert_eq!(p.dom.get_by_ref(p.at("Workspace.Board.Plank")).unwrap().properties.get(&ustr("Color")), Some(&Variant::Color3uint8(Color3uint8::new(9, 9, 9))), "the refused unit was written");
        assert_eq!(ref_prop(&p, "Workspace.Board.Link", "Value"), p.at("Workspace.Shelf.Sign"));
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "board"]);
    assert_eq!((code, unit_state(&v, "board")["state"].as_str()), (0, Some("replaced")), "{v}");

    // a person re-points the shelf's Generator: invisible to the bytes, but an edit
    {
        let mut p = shared.lock().unwrap();
        let other = p.at("ReplicatedStorage.Generators");
        let m = p.dom.insert(other, InstanceBuilder::new("ModuleScript").with_name("Other"));
        p.set("Workspace.Shelf", "Generator", Variant::Ref(m));
    }
    sign_change(&r, &repo, &copy, [7, 7, 7]);
    // main didn't change the reference: the person's re-point is kept
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    {
        let p = shared.lock().unwrap();
        assert_eq!(ref_prop(&p, "Workspace.Shelf", "Generator"), p.at("ReplicatedStorage.Generators.Other"), "the person's reference was overwritten");
    }
    // main re-points it too, elsewhere: a clash on the reference
    {
        let mut p = copy.lock().unwrap();
        let gens = p.at("ReplicatedStorage.Generators");
        let m = p.dom.insert(gens, InstanceBuilder::new("ModuleScript").with_name("Third"));
        p.set("Workspace.Shelf", "Generator", Variant::Ref(m));
    }
    let gens = p_at(&shared, "ReplicatedStorage.Generators");
    shared.lock().unwrap().dom.insert(gens, InstanceBuilder::new("ModuleScript").with_name("Third"));
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "shelf"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["commit", "-qam", "third"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    let c = &unit_state(&v, "shelf")["conflicts"][0];
    assert_eq!((c["prop"].as_str(), c["base"].as_str(), c["ours"].as_str(), c["live"].as_str()), (Some("Generator"), Some("ReplicatedStorage.Generators.Shelf"), Some("ReplicatedStorage.Generators.Third"), Some("ReplicatedStorage.Generators.Other")), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "shelf"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("replaced")), "{v}");
    let p = shared.lock().unwrap();
    assert_eq!(ref_prop(&p, "Workspace.Shelf", "Generator"), p.at("ReplicatedStorage.Generators.Third"));
}

#[test]
fn a_land_never_takes_over_what_it_didnt_put_at_the_path() {
    let home = temp_home("land-occupied");
    let (repo, r, _copy, _pa) = owned_shelf(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    // a person's own model at the path
    {
        let mut p = shared.lock().unwrap();
        let ws = p.at("Workspace");
        p.dom.insert(ws, InstanceBuilder::new("Model").with_name("Shelf"));
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(unit_state(&v, "shelf")["error"].as_str().unwrap().contains("doesn't manage"), "{v}");
    // --replace never takes it over either
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init", "--replace"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    {
        let p = shared.lock().unwrap();
        assert_eq!(p.dom.get_by_ref(p.at("Workspace.Shelf")).unwrap().class.as_str(), "Model");
    }
    // a marked unit no land put there, different from main's file
    {
        let mut p = shared.lock().unwrap();
        let s = p.at("Workspace.Shelf");
        p.dom.destroy(s);
        paste(&mut p, &repo, "shelf", "Workspace");
        p.set("Workspace.Shelf.Sign", "Anchored", Variant::Bool(false));
    }
    // (a refused land writes nothing, the code neither: the place still has no record)
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, v["codeAlreadyLanded"].as_bool(), unit_state(&v, "shelf")["state"].as_str()), (2, Some(false), Some("refused")), "{v}");
    assert!(unit_state(&v, "shelf")["error"].as_str().unwrap().contains("no land of this repo"), "{v}");
    assert!(attrs.lock().unwrap().keys().all(|k| !k.starts_with("GateLanded_")));
    // exactly main's file: stamped, nothing written
    {
        let mut p = shared.lock().unwrap();
        p.set("Workspace.Shelf.Sign", "Anchored", Variant::Bool(true));
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("alreadyThere")), "{v}");
    assert_eq!(record(&attrs)["world"]["units"]["shelf"]["path"], "Workspace.Shelf");
}

/// Lighting (a folder here: the fake goes by names) with `child` in it; Lighting itself.
fn with_lighting(p: &mut Place, child: Option<InstanceBuilder>) -> Ref {
    let root = p.dom.root_ref();
    let l = p.dom.insert(root, InstanceBuilder::new("Folder").with_name("Lighting"));
    if let Some(c) = child {
        p.dom.insert(l, c);
    }
    l
}

/// An Atmosphere with every property of its own, in the types Studio serializes them as.
fn atmosphere(density: f32, color: [f32; 3]) -> InstanceBuilder {
    InstanceBuilder::new("Atmosphere")
        .with_name("Atmosphere")
        .with_property("Density", density)
        .with_property("Offset", 0.25f32)
        .with_property("Color", Color3::new(color[0], color[1], color[2]))
        .with_property("Decay", Color3::new(0.42, 0.44, 0.47))
        .with_property("Glare", 0.0f32)
        .with_property("Haze", 1.5f32)
}

/// A repo whose copy `a` holds `child` in Lighting, added at `path` as an owned unit and
/// committed to main; copy `b` registered (no worktree). The add's answer too.
fn owned_lighting(home: &Path, child: InstanceBuilder, path: &str) -> (PathBuf, Running, Arc<Mutex<Place>>, Plugin, Value) {
    let (repo, project) = land_repo(home, "repo");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    register(&c, "b", None);
    let r = start(home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    with_lighting(&mut copy.lock().unwrap(), Some(child));
    let pa = Plugin::run(&r.base, &connect(&r, "a", &["world"]), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", path, "--owned"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "lighting"]);
    (repo, r, copy, pa, v)
}

fn prop_of(p: &Mutex<Place>, path: &str, prop: &str) -> Variant {
    let p = p.lock().unwrap();
    p.dom.get_by_ref(p.at(path)).unwrap().properties.get(&ustr(prop)).cloned().unwrap_or_else(|| panic!("no {path}.{prop}"))
}

#[test]
fn world_lighting_atmosphere_unit_pulls_pushes_and_lands() {
    let home = temp_home("lighting");
    let (repo, r, copy, _pa, v) = owned_lighting(&home, atmosphere(0.3, [0.78, 0.67, 0.55]), "Lighting.Atmosphere");
    // a unit right under a service: one instance, the file exactly what the copy wrote
    assert_eq!((v["unit"]["id"].as_str(), v["unit"]["class"].as_str()), (Some("atmosphere"), Some("Atmosphere")), "{v}");
    assert_eq!((units(&v)[0]["state"].as_str(), units(&v)[0]["idsSet"].as_u64()), (Some("pulled"), Some(1)), "{v}");
    let decl = std::fs::read_to_string(repo.join("world/units.json")).unwrap();
    assert!(decl.contains(r#""path":"Lighting.Atmosphere""#) && decl.contains(r#""owned":true"#), "{decl}");
    let v1 = git_bytes(&repo, &["cat-file", "-p", "HEAD:world/units/atmosphere.rbxm"]);
    assert_eq!(v1, copy.lock().unwrap().unit_bytes("atmosphere"), "the file isn't what the copy wrote");

    // a fresh copy whose Lighting has no Atmosphere: the push inserts it, byte-equal
    let place_b = Arc::new(Mutex::new(Place::new()));
    with_lighting(&mut place_b.lock().unwrap(), None);
    let _pb = Plugin::run(&r.base, &connect(&r, "b", &["world"]), place_b.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "push", "--copy", "b"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((units(&v)[0]["state"].as_str(), units(&v)[0]["exact"].as_bool(), units(&v)[0]["applied"].as_u64()), (Some("pushed"), Some(true), Some(1)), "{v}");
    assert_eq!(place_b.lock().unwrap().unit_bytes("atmosphere"), v1);

    // the shared place's Lighting has no Atmosphere either: the first land inserts it there
    let shared = Arc::new(Mutex::new(Place::new()));
    with_lighting(&mut shared.lock().unwrap(), None);
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, v["state"].as_str(), unit_state(&v, "atmosphere")["state"].as_str()), (0, Some("done"), Some("inserted")), "{v}");
    assert_eq!(shared.lock().unwrap().unit_bytes("atmosphere"), v1, "the landed unit isn't main's file");
    assert_eq!(record(&attrs)["world"]["units"]["atmosphere"]["path"], "Lighting.Atmosphere");

    // tuning the look changes the unit's root itself: property sets, never a replace
    {
        let mut p = copy.lock().unwrap();
        p.set("Lighting.Atmosphere", "Density", Variant::Float32(0.45));
        p.set("Lighting.Atmosphere", "Color", Variant::Color3(Color3::new(0.9, 0.5, 0.3)));
    }
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "atmosphere"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    let words = units(&v)[0]["changes"].to_string();
    assert!(words.contains("Density") && words.contains("Color"), "{words}");
    git(&repo, &["commit", "-qam", "denser"]);
    let v2 = git_bytes(&repo, &["cat-file", "-p", "HEAD:world/units/atmosphere.rbxm"]);
    let (code, v, _) = cli(&r, &repo, &["world", "push", "--copy", "b"]);
    assert_eq!(code, 0, "{v}");
    let u = &units(&v)[0];
    assert_eq!((u["state"].as_str(), u["exact"].as_bool(), u["replacedWhole"].as_bool(), u["applied"].as_u64()), (Some("pushed"), Some(true), Some(false), Some(2)), "{v}");
    assert_eq!(place_b.lock().unwrap().unit_bytes("atmosphere"), v2);

    // the land merges them in; nothing refuses without --replace
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "atmosphere")["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(prop_of(&shared, "Lighting.Atmosphere", "Density"), Variant::Float32(0.45));
    assert_eq!(prop_of(&shared, "Lighting.Atmosphere", "Color"), Variant::Color3(Color3::new(0.9, 0.5, 0.3)));
    assert_eq!(shared.lock().unwrap().unit_bytes("atmosphere"), v2);

    // a person's Haze in the shared place stays through the next land
    shared.lock().unwrap().set("Lighting.Atmosphere", "Haze", Variant::Float32(2.5));
    copy.lock().unwrap().set("Lighting.Atmosphere", "Density", Variant::Float32(0.5));
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "atmosphere"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    git(&repo, &["commit", "-qam", "denser still"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "atmosphere")["state"].as_str()), (0, Some("merged")), "{v}");
    assert!(unit_state(&v, "atmosphere")["kept"].to_string().contains("Haze"), "{v}");
    assert_eq!(prop_of(&shared, "Lighting.Atmosphere", "Density"), Variant::Float32(0.5));
    assert_eq!(prop_of(&shared, "Lighting.Atmosphere", "Haze"), Variant::Float32(2.5), "the person's edit was lost");
}

#[test]
fn world_lighting_sky_occupied_by_unmanaged_refuses() {
    let home = temp_home("lighting-sky");
    let sky = |stars: i32, back: &str| {
        InstanceBuilder::new("Sky")
            .with_name("Sky")
            .with_property("StarCount", stars)
            .with_property("CelestialBodiesShown", true)
            .with_property("SkyboxBackContent", rbx_dom_weak::types::Content::from_uri(back))
    };
    let (repo, r, _copy, _pa, v) = owned_lighting(&home, sky(3000, "rbxassetid://1"), "Lighting.Sky");
    assert_eq!((v["unit"]["id"].as_str(), v["unit"]["class"].as_str()), (Some("sky"), Some("Sky")), "{v}");
    // the person's own Sky at the path (only one Sky shows, so gate never adds a second)
    let shared = Arc::new(Mutex::new(Place::new()));
    with_lighting(&mut shared.lock().unwrap(), Some(sky(500, "rbxassetid://2")));
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    for args in [&["--init"][..], &["--init", "--replace"][..]] {
        let (code, v, _) = land(&r, &repo, "PC-A", args);
        assert_eq!((code, unit_state(&v, "sky")["state"].as_str()), (2, Some("refused")), "{args:?}: {v}");
        let error = unit_state(&v, "sky")["error"].as_str().unwrap();
        assert!(error.contains("doesn't manage") && error.contains("Lighting.Sky") && error.contains("gate world adopt sky --shared"), "{error}");
    }
    // the person's Sky is untouched and unmarked, and nothing was recorded
    let p = shared.lock().unwrap();
    let theirs = p.at("Lighting.Sky");
    assert_eq!(p.dom.get_by_ref(p.at("Lighting")).unwrap().children().len(), 1, "a second Sky went in");
    let s = p.dom.get_by_ref(theirs).unwrap();
    assert_eq!(s.properties.get(&ustr("StarCount")), Some(&Variant::Int32(500)));
    assert!(attr_str(&p.dom, theirs, "GateUnit").is_none() && attr_str(&p.dom, theirs, "GateId").is_none(), "the person's Sky was marked");
    assert!(attrs.lock().unwrap().keys().all(|k| !k.starts_with("GateLanded_")));
}

#[test]
fn edits_racing_a_land_are_never_stamped_as_gates() {
    let home = temp_home("land-race");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    // an old plugin without worldLand: the world plan can't read, so nothing lands (exit 1)
    let ps = Plugin::shared(&r.base, &connect_place_with(&r, &attrs, "PC-A", &["test", "world"]), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Nothing was written") && v["error"].as_str().unwrap().contains("gate plugin install"), "{v}");
    assert!(attrs.lock().unwrap().keys().all(|k| !k.starts_with("GateLanded_")), "the record moved");
    drop(ps);
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, v["codeAlreadyLanded"].as_bool(), unit_state(&v, "shelf")["state"].as_str()), (0, Some(false), Some("inserted")), "{v}");

    // a person edits another property between gate's read and its write: the unit is read and
    // planned again, and lands merged
    shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| p.set("Workspace.Shelf.Sign", "Anchored", Variant::Bool(false))));
    sign_change(&r, &repo, &copy, [0, 200, 0]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    // the plan saw no live edit; the merge that landed kept the person's: the land says so
    assert!(v["warnings"].to_string().contains("shelf: landed merged with 1 live edit(s) your copy didn't have (under kept; the plan said 0"), "{v}");
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(0, 200, 0)));
    {
        let p = shared.lock().unwrap();
        assert_eq!(p.dom.get_by_ref(p.at("Workspace.Shelf.Sign")).unwrap().properties.get(&ustr("Anchored")), Some(&Variant::Bool(false)));
    }

    // ... the same property: refused at the second plan (the code is in already), stamp unchanged
    let stamp = record(&attrs)["world"]["units"]["shelf"].clone();
    shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| p.set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(3, 3, 3)))));
    std::fs::write(repo.join("out/A.luau"), "return 'race'
").unwrap();
    git(&repo, &["commit", "-qam", "race"]);
    sign_change(&r, &repo, &copy, [0, 0, 200]);
    let main = git(&repo, &["rev-parse", "main"]).trim().to_string();
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str(), v["landed"].as_str()), (2, Some("refused"), Some(main.as_str())), "{v}");
    assert_eq!(record(&attrs)["world"]["units"]["shelf"], stamp);
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(3, 3, 3)));
    let gid = unit_state(&v, "shelf")["conflicts"][0]["gid"].as_str().unwrap().to_string();
    let (code, v, _) = land(&r, &repo, "PC-A", &["--take-ours", &format!("shelf/{gid}.Color")]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");

    // someone writes a property gate just wrote, while gate waits to read it back: contended,
    // the old stamp stays, and the next land shows the clash
    let stamp = record(&attrs)["world"]["units"]["shelf"].clone();
    shared.lock().unwrap().after_write.push(Box::new(|p: &mut Place| p.set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(8, 8, 8)))));
    sign_change(&r, &repo, &copy, [5, 5, 5]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("contended")), "{v}");
    let c = &unit_state(&v, "shelf")["contended"][0];
    assert_eq!((c["prop"].as_str(), c["ours"].as_str(), c["now"].as_str()), (Some("Color"), Some("RGB(5, 5, 5)"), Some("RGB(8, 8, 8)")), "{v}");
    assert_eq!(record(&attrs)["world"]["units"]["shelf"], stamp);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(unit_state(&v, "shelf")["conflicts"].to_string().contains("RGB(8, 8, 8)"), "{v}");
    // an edit to another property while gate reads back is just kept
    shared.lock().unwrap().after_write.push(Box::new(|p: &mut Place| p.set("Workspace.Shelf.Sign", "Anchored", Variant::Bool(true))));
    let (code, v, _) = land(&r, &repo, "PC-A", &["--take-ours", &format!("shelf/{gid}")]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");

    // written, then the read-back failed: unstamped (never "nothing was written"); the next
    // land finds main's values there and stamps it
    let before = record(&attrs)["world"]["units"]["shelf"].clone();
    shared.lock().unwrap().fail_finish = true;
    sign_change(&r, &repo, &copy, [6, 6, 6]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("unstamped")), "{v}");
    assert!(!unit_state(&v, "shelf")["error"].as_str().unwrap().contains("nothing of"), "{v}");
    assert_eq!(sign_color(&shared), Variant::Color3uint8(Color3uint8::new(6, 6, 6)));
    assert_eq!(record(&attrs)["world"]["units"]["shelf"], before);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("alreadyThere")), "{v}");

    // a whole-unit replace raced by an edit during the read-back: changedDuringLand (the edit
    // stays and merges next time)
    shared.lock().unwrap().after_write.push(Box::new(|p: &mut Place| p.set("Workspace.Shelf.Sign", "Anchored", Variant::Bool(false))));
    sign_change(&r, &repo, &copy, [7, 7, 7]);
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "shelf"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("changedDuringLand")), "{v}");
    assert!(unit_state(&v, "shelf")["changes"].to_string().contains("Anchored true -> false"), "{v}");
}

#[test]
fn a_cframe_studio_settled_is_no_edit_in_a_whole_land() {
    let home = temp_home("land-settled");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    // the Sign's CFrame, `dx` studs along x from main's [0, 4, 0]
    let sign_at = |dx: f32| Variant::CFrame(CFrame::new(Vector3::new(dx, 4.0, 0.0), Matrix3::identity()));
    // main's file, pasted by hand (no stamp), with the Sign 0.01 studs away: it differs
    {
        let mut p = shared.lock().unwrap();
        paste(&mut p, &repo, "shelf", "Workspace");
        p.set("Workspace.Shelf.Sign", "CFrame", sign_at(0.01));
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(unit_state(&v, "shelf")["error"].as_str().unwrap().contains("no land of this repo"), "{v}");
    // ... settled 2.5e-4 studs away: already there, not "differs from main's file"
    shared.lock().unwrap().set("Workspace.Shelf.Sign", "CFrame", sign_at(2.5e-4));
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("alreadyThere")), "{v}");

    // a whole-unit replace whose read-back finds the Sign settled 2.5e-4 studs away (a joint
    // restored after the write): replaced, not a person's edit
    shared.lock().unwrap().after_write.push(Box::new(move |p: &mut Place| p.set("Workspace.Shelf.Sign", "CFrame", sign_at(2.5e-4))));
    sign_change(&r, &repo, &copy, [7, 7, 7]);
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "shelf"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("replaced")), "{v}");
    // ... and moved 0.01 studs meanwhile: changedDuringLand
    shared.lock().unwrap().after_write.push(Box::new(move |p: &mut Place| p.set("Workspace.Shelf.Sign", "CFrame", sign_at(0.01))));
    sign_change(&r, &repo, &copy, [8, 8, 8]);
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "shelf"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("changedDuringLand")), "{v}");
    assert!(unit_state(&v, "shelf")["changes"].to_string().contains("CFrame"), "{v}");
}

#[test]
fn a_land_whose_world_write_is_never_reported_says_unknown() {
    let home = temp_home("land-lost");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");
    let stamp = record(&attrs)["world"]["units"]["shelf"].clone();
    std::fs::write(repo.join("out/A.luau"), "return 'lost'
").unwrap();
    sign_change(&r, &repo, &copy, [1, 2, 3]);
    let main = git(&repo, &["rev-parse", "main"]).trim().to_string();

    // first with code in the same land, the plugin dying before it wrote; then units only, dying
    // after it wrote: gate can't tell which, and never says done or planned
    for units_only in [false, true] {
        let mut p = shared.lock().unwrap();
        p.lose_apply = true;
        if units_only {
            p.before_apply.push(Box::new(|p: &mut Place| p.set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(1, 2, 3)))));
        }
        drop(p);
        let (code, v, _) = land(&r, &repo, "PC-A", &[]);
        assert!(!shared.lock().unwrap().lose_apply, "the plugin never got the apply job: {v}");
        assert_eq!((code, v["state"].as_str(), unit_state(&v, "shelf")["state"].as_str()), (1, Some("failed"), Some("unknown")), "{v}");
        assert!(unit_state(&v, "shelf")["error"].as_str().unwrap().contains("unknown"), "{v}");
        assert!(v["error"].as_str().unwrap().contains("not every world unit"), "{v}");
        assert_eq!((v["landed"].as_str(), v["codeAlreadyLanded"].as_bool()), (Some(main.as_str()), Some(units_only)), "{v}");
        assert_eq!(record(&attrs)["world"]["units"]["shelf"], stamp, "the old stamp stays");
    }

    // the next land reads it again
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, v["state"].as_str(), unit_state(&v, "shelf")["state"].as_str()), (0, Some("done"), Some("alreadyThere")), "{v}");
}

#[test]
fn owned_units_land_from_a_project_in_a_subfolder() {
    let home = temp_home("land-sub");
    let wt = home.join("repo");
    std::fs::create_dir_all(wt.join("game/out")).unwrap();
    git(&wt, &["init", "-q", "-b", "main"]);
    set_test_config(&wt, "false");
    std::fs::write(
        wt.join("game/default.project.json"),
        r#"{"name":"t","servePlaceIds":[1],"gate":{"world":"world"},"tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}}}}"#,
    )
    .unwrap();
    std::fs::write(wt.join("game/out/A.luau"), "return 'a'\n").unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "init"]);
    let repo = gate::copies::worktree_of(&wt).0.unwrap();
    let project = repo.join("game/default.project.json");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let r = start(&home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = copy.lock().unwrap();
        let g = add_generator(&mut p);
        build_shelf(&mut p, g);
    }
    let _pa = Plugin::run(&r.base, &connect(&r, "a", &["world"]), copy.clone());
    let proj = project.to_string_lossy().to_string();
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Shelf", "--owned", "--project", &proj]);
    assert_eq!(code, 0, "{v}");
    assert!(repo.join("game/world/units/shelf.rbxm").exists());
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "shelf"]);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init", "--project", &proj]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");
}

#[test]
fn a_pull_keeps_a_recorded_reference_whose_target_the_copy_lacks() {
    let home = temp_home("pull-keep");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let refs = std::fs::read_to_string(repo.join("world/units/shelf.refs.json")).unwrap();
    // the generator is gone from the copy (the reference is empty there now)
    {
        let mut p = copy.lock().unwrap();
        let g = p.at("ReplicatedStorage.Generators.Shelf");
        p.dom.destroy(g);
    }
    copy.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(3, 3, 3)));
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "shelf"]);
    assert_eq!(code, 0, "{v}");
    assert!(v["warnings"].to_string().contains("kept the recorded reference"), "{v}");
    assert_eq!(std::fs::read_to_string(repo.join("world/units/shelf.refs.json")).unwrap(), refs);
    // cleared on purpose (its target is still there): dropped
    {
        let mut p = copy.lock().unwrap();
        add_generator(&mut p);
        p.set("Workspace.Shelf", "Generator", Variant::Ref(Ref::none()));
    }
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "shelf"]);
    assert_eq!(code, 0, "{v}");
    assert!(!repo.join("world/units/shelf.refs.json").exists(), "{v}");
}

/// Workspace.Dock.Post: a part outside every unit.
fn build_dock(p: &mut Place) {
    let ws = p.at("Workspace");
    let dock = p.dom.insert(ws, InstanceBuilder::new("Model").with_name("Dock"));
    p.dom.insert(dock, part("Post", [10.0, 1.0, 0.0], [80, 60, 40]));
}

/// Workspace.Crate's children as a builder script makes them (no GateIds): a box welded to the
/// dock's post, and a lid.
fn build_crate_children(p: &mut Place, crate_: Ref, color: [u8; 3]) {
    let post = p.at("Workspace.Dock.Post");
    let b = p.dom.insert(crate_, part("Box", [8.0, 1.0, 0.0], color));
    p.dom.insert(b, InstanceBuilder::new("Weld").with_name("ToPost").with_property("Part0", b).with_property("Part1", post));
    p.dom.insert(crate_, part("Lid", [8.0, 2.0, 0.0], [100, 100, 100]));
}

fn gid_at(p: &Mutex<Place>, path: &str) -> String {
    let p = p.lock().unwrap();
    gid_of(&p.dom, p.at(path)).unwrap_or_else(|| panic!("{path} has no GateId"))
}

fn children_named(p: &Mutex<Place>, path: &str, name: &str) -> Vec<Ref> {
    let p = p.lock().unwrap();
    let at = p.at(path);
    p.dom.get_by_ref(at).unwrap().children().iter().copied().filter(|c| p.dom.get_by_ref(*c).unwrap().name == name).collect()
}

/// A copy holding Workspace.Crate (a box welded to the dock's post, a lid) pulled into a
/// committed `world/units/crate.rbxm`, with its joints sidecar.
fn pulled_crate(home: &Path) -> (PathBuf, Running, Arc<Mutex<Place>>, Plugin) {
    let (repo, project) = land_repo(home, "repo");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let r = start(home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = copy.lock().unwrap();
        build_dock(&mut p);
        let ws = p.at("Workspace");
        let crate_ = p.dom.insert(ws, InstanceBuilder::new("Model").with_name("Crate"));
        build_crate_children(&mut p, crate_, [150, 90, 30]);
    }
    let pa = Plugin::run(&r.base, &connect(&r, "a", &["world"]), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Crate"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "crate"]);
    (repo, r, copy, pa)
}

/// Puts the crate's box after its lid in the copy (as a replace in the place it came from does).
fn box_last(copy: &Mutex<Place>) {
    let mut p = copy.lock().unwrap();
    let (b, crate_) = (p.at("Workspace.Crate.Box"), p.at("Workspace.Crate"));
    p.dom.transfer_within(b, crate_);
}

#[test]
fn a_pull_whose_only_change_is_child_order_keeps_the_file() {
    let home = temp_home("pull-order");
    let (repo, r, copy, _pa) = pulled_crate(&home);
    let file = repo.join("world/units/crate.rbxm");
    let joints_file = repo.join("world/units/crate.joints.json");
    let (bytes, joints) = (std::fs::read(&file).unwrap(), std::fs::read(&joints_file).unwrap());
    box_last(&copy);
    // the sidecar is gone from the worktree: the pull still writes it
    std::fs::remove_file(&joints_file).unwrap();
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "crate"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(state_of(&v, "crate"), "unchanged", "{v}");
    assert_eq!(units(&v)[0]["changes"], json!(["Crate: children in another order"]), "{v}");
    assert_eq!(std::fs::read(&file).unwrap(), bytes, "the file keeps its bytes");
    assert_eq!(std::fs::read(&joints_file).unwrap(), joints, "the joints are saved");
    assert!(v["warnings"].to_string().contains("crate: the copy holds Crate's children in another order than the file"), "{v}");
    assert_eq!(git(&repo, &["status", "--porcelain"]), "", "{v}");
    // a push puts the copy back in the file's order, and the next pull is quiet
    let (code, v, _) = cli(&r, &repo, &["world", "push", "crate"]);
    assert_eq!(code, 0, "{v}");
    {
        let p = copy.lock().unwrap();
        let kids: Vec<String> = p.dom.get_by_ref(p.at("Workspace.Crate")).unwrap().children().iter().map(|c| p.dom.get_by_ref(*c).unwrap().name.clone()).collect();
        assert_eq!(kids, ["Box", "Lid"], "{v}");
    }
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "crate"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((state_of(&v, "crate"), &units(&v)[0]["changes"]), ("unchanged".into(), &json!([])), "{v}");
    assert!(!v["warnings"].to_string().contains("in another order"), "{v}");
}

/// A fresh copy lists children in another order by itself (Studio reorders a Team Create place's
/// once it was saved or opened again), and nobody touched the unit: clean, the parents named.
#[test]
fn status_says_clean_when_only_the_child_order_differs() {
    let home = temp_home("status-order");
    let (repo, r, copy, _pa) = pulled_crate(&home);
    let status = || {
        let (code, v, _) = cli(&r, &repo, &["world", "status", "crate"]);
        assert_eq!(code, 0, "{v}");
        v
    };
    let v = status();
    assert_eq!((state_of(&v, "crate"), &units(&v)[0]["reordered"]), ("clean".into(), &Value::Null), "{v}");
    box_last(&copy);
    let v = status();
    assert_eq!((state_of(&v, "crate"), &units(&v)[0]["reordered"], &units(&v)[0]["changes"]), ("clean".into(), &json!(["Crate"]), &Value::Null), "{v}");
    // a duplicate made in the copy has the same GateId, so in words only the order differs
    let dup = {
        let mut p = copy.lock().unwrap();
        let (lid, crate_) = (p.at("Workspace.Crate.Lid"), p.at("Workspace.Crate"));
        let i = p.dom.get_by_ref(lid).unwrap();
        let (class, name, props) = (i.class, i.name.clone(), i.properties.clone());
        let d = p.dom.insert(crate_, InstanceBuilder::new(class).with_name(name));
        p.dom.get_by_ref_mut(d).unwrap().properties = props;
        d
    };
    let v = status();
    assert_eq!((state_of(&v, "crate"), &units(&v)[0]["reordered"]), ("editedInCopy".into(), &Value::Null), "{v}");
    copy.lock().unwrap().dom.destroy(dup);
    // and a real change beside the order is an edit
    copy.lock().unwrap().set("Workspace.Crate.Lid", "Anchored", Variant::Bool(false));
    let v = status();
    assert_eq!((state_of(&v, "crate"), &units(&v)[0]["reordered"]), ("editedInCopy".into(), &Value::Null), "{v}");
    assert!(units(&v)[0]["changes"].to_string().contains("Crate.Lid: Anchored"), "{v}");
}

#[test]
fn a_pull_with_order_and_a_real_change_writes_the_file() {
    let home = temp_home("pull-order-change");
    let (repo, r, copy, _pa) = pulled_crate(&home);
    let file = repo.join("world/units/crate.rbxm");
    let bytes = std::fs::read(&file).unwrap();
    box_last(&copy);
    copy.lock().unwrap().set("Workspace.Crate.Lid", "Anchored", Variant::Bool(false));
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "crate"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(state_of(&v, "crate"), "pulled", "{v}");
    let changes = units(&v)[0]["changes"].to_string();
    assert!(changes.contains("Crate: children in another order") && changes.contains("Crate.Lid: Anchored"), "{v}");
    assert_ne!(std::fs::read(&file).unwrap(), bytes, "the file is written");
    assert!(!v["warnings"].to_string().contains("in another order than the file"), "{v}");
}

#[test]
fn a_cross_unit_weld_survives_and_a_builder_rebuild_lands_as_property_changes() {
    let home = temp_home("land-weld");
    let (repo, project) = land_repo(&home, "repo");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let r = start(&home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = copy.lock().unwrap();
        build_dock(&mut p);
        let ws = p.at("Workspace");
        let crate_ = p.dom.insert(ws, InstanceBuilder::new("Model").with_name("Crate"));
        build_crate_children(&mut p, crate_, [150, 90, 30]);
    }
    let _pa = Plugin::run(&r.base, &connect(&r, "a", &["world"]), copy.clone());
    // not owned: a unit people may edit live too, landed the same way
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Crate"]);
    assert_eq!(code, 0, "{v}");
    // Studio's file drops the weld (its other part is outside); the sidecar keeps it
    let joints: Value = serde_json::from_slice(&std::fs::read(repo.join("world/units/crate.joints.json")).unwrap()).unwrap();
    assert_eq!((joints[0]["name"].as_str(), joints[0]["part1"].as_str()), (Some("ToPost"), Some("Workspace.Dock.Post")), "{joints}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "crate"]);

    let shared = Arc::new(Mutex::new(Place::new()));
    build_dock(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "crate")["state"].as_str(), unit_state(&v, "crate")["owned"].as_bool()), (0, Some("inserted"), Some(false)), "{v}");
    assert_eq!(v["world"]["owned"], json!([]), "{v}");
    let weld_ok = |shared: &Mutex<Place>| {
        let p = shared.lock().unwrap();
        let welds: Vec<Ref> = p.dom.get_by_ref(p.at("Workspace.Crate.Box")).unwrap().children().iter().copied().filter(|c| p.dom.get_by_ref(*c).unwrap().name == "ToPost").collect();
        assert_eq!(welds.len(), 1, "the weld across units isn't there once");
        let w = p.dom.get_by_ref(welds[0]).unwrap();
        assert_eq!(w.properties.get(&ustr("Part1")), Some(&Variant::Ref(p.at("Workspace.Dock.Post"))));
        assert_eq!(w.properties.get(&ustr("Part0")), Some(&Variant::Ref(p.at("Workspace.Crate.Box"))));
    };
    weld_ok(&shared);
    let box_ref = p_at(&shared, "Workspace.Crate.Box");
    let box_gid = gid_at(&shared, "Workspace.Crate.Box");

    // in the shared place: a person points something at the box and unanchors it
    {
        let mut p = shared.lock().unwrap();
        let ws = p.at("Workspace");
        p.dom.insert(ws, InstanceBuilder::new("ObjectValue").with_name("Pointer").with_property("Value", box_ref));
        p.set("Workspace.Crate.Box", "Anchored", Variant::Bool(false));
    }
    // in the copy: the builder script throws the crate's insides away and builds them again,
    // with a new box colour
    {
        let mut p = copy.lock().unwrap();
        let crate_ = p.at("Workspace.Crate");
        for ch in p.dom.get_by_ref(crate_).unwrap().children().to_vec() {
            p.dom.destroy(ch);
        }
        build_crate_children(&mut p, crate_, [0, 0, 255]);
    }
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "crate"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    assert_eq!(gid_at(&copy, "Workspace.Crate.Box"), box_gid, "the rebuilt box didn't inherit its id");
    git(&repo, &["commit", "-qam", "rebuild"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "crate");
    assert_eq!((code, u["state"].as_str()), (0, Some("merged")), "{v}");
    let ops: Vec<&str> = u["ops"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(!ops.is_empty() && ops.iter().all(|o| o.starts_with("set ")), "a rebuild should land as property changes: {ops:?}");
    {
        let p = shared.lock().unwrap();
        let b = p.at("Workspace.Crate.Box");
        assert_eq!(b, box_ref, "the box was replaced, not changed");
        let props = &p.dom.get_by_ref(b).unwrap().properties;
        assert_eq!(props.get(&ustr("Color")), Some(&Variant::Color3uint8(Color3uint8::new(0, 0, 255))));
        assert_eq!(props.get(&ustr("Anchored")), Some(&Variant::Bool(false)), "the person's edit was lost");
        assert_eq!(ref_prop(&p, "Workspace.Pointer", "Value"), box_ref);
    }
    weld_ok(&shared);

    // a new weld from the lid to the post: only the joints sidecar changes, and it lands
    {
        let mut p = copy.lock().unwrap();
        let (lid, post) = (p.at("Workspace.Crate.Lid"), p.at("Workspace.Dock.Post"));
        p.dom.insert(lid, InstanceBuilder::new("Weld").with_name("LidToPost").with_property("Part0", lid).with_property("Part1", post));
    }
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "crate"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["commit", "-qam", "lid weld"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "crate")["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(children_named(&shared, "Workspace.Crate.Lid", "LidToPost").len(), 1, "the new weld didn't land: {v}");
    weld_ok(&shared);
}

#[test]
fn a_hand_added_part_is_paired_not_inserted_twice_and_deleting_a_live_edit_refuses() {
    let home = temp_home("land-pair");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");

    // a person adds a lamp to the shelf in the shared place, and it reaches the copy too
    for p in [&shared, &copy] {
        let mut p = p.lock().unwrap();
        let shelf = p.at("Workspace.Shelf");
        p.dom.insert(shelf, part("Lamp", [0.0, 6.0, 0.0], [255, 255, 200]));
    }
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    git(&repo, &["commit", "-qam", "lamp"]);
    let lamp_gid = gid_at(&copy, "Workspace.Shelf.Lamp");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str()), (0, Some("merged")), "{v}");
    assert!(u["ops"].as_array().unwrap().iter().any(|o| o.as_str().unwrap().starts_with("give ")), "{v}");
    assert_eq!(children_named(&shared, "Workspace.Shelf", "Lamp").len(), 1, "the lamp went in twice");
    assert_eq!(gid_at(&shared, "Workspace.Shelf.Lamp"), lamp_gid);
    // and the next land has nothing to do with it
    sign_change(&r, &repo, &copy, [1, 2, 3]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(u["ops"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(children_named(&shared, "Workspace.Shelf", "Lamp").len(), 1);

    // the person recolours the lamp live; main deletes it: refused, nothing written
    shared.lock().unwrap().set("Workspace.Shelf.Lamp", "Color", Variant::Color3uint8(Color3uint8::new(255, 0, 0)));
    {
        let mut p = copy.lock().unwrap();
        let lamp = p.at("Workspace.Shelf.Lamp");
        p.dom.destroy(lamp);
    }
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "shelf"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["commit", "-qam", "no lamp"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str()), (2, Some("refused")), "{v}");
    assert_eq!(u["conflicts"][0]["gid"].as_str(), Some(lamp_gid.as_str()), "{v}");
    assert_eq!(children_named(&shared, "Workspace.Shelf", "Lamp").len(), 1, "a refused land deleted the lamp");
    // with the person's yes: main's delete wins
    let (code, v, _) = land(&r, &repo, "PC-A", &["--take-ours", &format!("shelf/{lamp_gid}")]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert!(children_named(&shared, "Workspace.Shelf", "Lamp").is_empty());
}

/// The owned shelf with parts A, B and C, landed into a fresh shared place; main then puts A
/// last and unanchors it. With `person_too`, a person in the shared place unanchored A as well,
/// so the order is all that is left to land.
fn shelf_reordered(home: &Path, person_too: bool) -> (PathBuf, Running, Arc<Mutex<Place>>, Attrs, Vec<Plugin>) {
    let (repo, r, copy, pa) = owned_shelf(home);
    {
        let mut p = copy.lock().unwrap();
        let shelf = p.at("Workspace.Shelf");
        for (n, name) in ["A", "B", "C"].into_iter().enumerate() {
            p.dom.insert(shelf, part(name, [n as f32, 8.0, 0.0], [10, 20, 30]));
        }
    }
    pull_and_commit(&r, &repo, "parts");
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");
    {
        let mut p = copy.lock().unwrap();
        let (a, shelf) = (p.at("Workspace.Shelf.A"), p.at("Workspace.Shelf"));
        p.dom.transfer_within(a, shelf);
        p.set("Workspace.Shelf.A", "Anchored", Variant::Bool(false));
    }
    pull_and_commit(&r, &repo, "A last");
    if person_too {
        shared.lock().unwrap().set("Workspace.Shelf.A", "Anchored", Variant::Bool(false));
    }
    (repo, r, shared, attrs, vec![pa, ps])
}

fn shelf_names(p: &Mutex<Place>) -> Vec<String> {
    let p = p.lock().unwrap();
    let s = p.at("Workspace.Shelf");
    p.dom.get_by_ref(s).unwrap().children().iter().map(|c| p.dom.get_by_ref(*c).unwrap().name.clone()).collect()
}

#[test]
fn a_reorder_only_land_with_an_old_plugin_refuses_and_keeps_the_stamp() {
    let home = temp_home("land-order-old");
    let (repo, r, shared, attrs, _plugins) = shelf_reordered(&home, true);
    let stamp = record(&attrs)["world"]["units"]["shelf"].clone();
    shared.lock().unwrap().no_order = true;
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str()), (2, Some("refused")), "{v}");
    let why = u["error"].as_str().unwrap();
    assert!(why.contains("child order") && why.contains("too old") && why.contains("gate plugin install") && why.contains("restart its Studio"), "{why}");
    assert_eq!(record(&attrs)["world"]["units"]["shelf"], stamp, "the stamp stays");
    assert_eq!(shelf_names(&shared), ["Generated", "Sign", "A", "B", "C"]);
    // the plugin updated: main's order lands
    shared.lock().unwrap().no_order = false;
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(shelf_names(&shared), ["Generated", "Sign", "B", "C", "A"]);
    assert_ne!(record(&attrs)["world"]["units"]["shelf"]["blob"], stamp["blob"]);
}

#[test]
fn a_land_with_an_old_plugin_warns_that_mains_child_order_wasnt_applied() {
    let home = temp_home("land-order-warn");
    let (repo, r, shared, _attrs, _plugins) = shelf_reordered(&home, false);
    shared.lock().unwrap().no_order = true;
    let (code, v, _) = land(&r, &repo, "PC-A", &["--dry-run"]);
    assert_eq!(code, 0, "{v}");
    assert!(unit_state(&v, "shelf")["warnings"].to_string().contains("child order under Shelf wasn't applied"), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    let w = v["warnings"].to_string();
    assert!(w.contains("shelf: main's child order under Shelf wasn't applied") && w.contains("gate plugin install"), "{v}");
    // the unanchor landed, the order didn't
    assert_eq!(prop_at(&shared, "Workspace.Shelf.A", "Anchored"), Some(Variant::Bool(false)));
    assert_eq!(shelf_names(&shared), ["Generated", "Sign", "A", "B", "C"]);
}

/// With half of the unit in, the next land would take the rest of main's changes for a person's.
#[test]
fn a_unit_waits_whole_while_a_script_the_land_would_close_is_open() {
    let home = temp_home("land-open-script");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let source = |text: &str| Variant::String(text.into());
    {
        let mut p = copy.lock().unwrap();
        let shelf = p.at("Workspace.Shelf");
        p.dom.insert(shelf, InstanceBuilder::new("Script").with_name("Opener").with_property("Source", source("print(1)")));
    }
    pull_and_commit(&r, &repo, "a script");
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");
    let now = || (shared.lock().unwrap().unit_bytes("shelf"), record(&attrs)["world"]["units"]["shelf"].clone());
    let before = now();
    {
        let mut p = copy.lock().unwrap();
        p.set("Workspace.Shelf.Opener", "Source", source("print(2)"));
        p.set("Workspace.Shelf.Sign", "Anchored", Variant::Bool(false));
    }
    pull_and_commit(&r, &repo, "main changes it");
    // someone has it open: it says which, and leaves the sign alone too
    shared.lock().unwrap().open.insert("Workspace.Shelf.Opener".into());
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str()), (2, Some("notApplied")), "{v}");
    let why = u["error"].as_str().unwrap();
    assert!(why.contains("Workspace.Shelf.Opener is open in an editor in Studio; close it there") && why.contains("nothing of shelf was written; land again)"), "{why}");
    assert!(now() == before, "neither the unit nor its stamp changed");
    // main's file whole over the unit: it waits too, and says the flag it needs again
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "shelf"]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str()), (2, Some("notApplied")), "{v}");
    assert!(u["error"].as_str().unwrap().contains("nothing of shelf was written; land again with --replace shelf)"), "{v}");
    assert!(now() == before, "neither the unit nor its stamp changed");
    // an older plugin doesn't look, open or not: no op that could close an editor is sent to it
    shared.lock().unwrap().no_open_scripts = true;
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str()), (2, Some("refused")), "{v}");
    let why = u["error"].as_str().unwrap();
    assert!(why.contains("Shelf.Opener") && why.contains("too old") && why.contains("gate plugin install") && why.contains("restart its Studio"), "{why}");
    assert!(now() == before, "neither the unit nor its stamp changed");
    // closed, with the plugin up to date
    {
        let mut p = shared.lock().unwrap();
        p.no_open_scripts = false;
        p.open.clear();
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(prop_at(&shared, "Workspace.Shelf.Opener", "Source"), Some(source("print(2)")));
    assert_eq!(prop_at(&shared, "Workspace.Shelf.Sign", "Anchored"), Some(Variant::Bool(false)));
}

/// The whole-unit pass that puts the sibling order right waits for any open script, with the ops
/// in already: the unit isn't replaced then, and the push says so.
#[test]
fn a_push_whose_whole_unit_pass_waits_doesnt_say_it_replaced_the_unit() {
    let home = temp_home("push-second-pass-open");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    {
        let mut p = copy.lock().unwrap();
        let shelf = p.at("Workspace.Shelf");
        p.dom.insert(shelf, InstanceBuilder::new("Script").with_name("Opener"));
        for (n, name) in ["A", "B"].into_iter().enumerate() {
            p.dom.insert(shelf, part(name, [n as f32, 8.0, 0.0], [10, 20, 30]));
        }
    }
    pull_and_commit(&r, &repo, "a script and parts");
    let mains = copy.lock().unwrap().unit_bytes("shelf");
    // only a replace puts A's class right, and a replace puts it last
    {
        let mut p = copy.lock().unwrap();
        let a = p.at("Workspace.Shelf.A");
        p.dom.get_by_ref_mut(a).unwrap().class = ustr("WedgePart");
        p.open.insert("Workspace.Shelf.Opener".into());
    }
    let push = || {
        let (code, v, _) = cli(&r, &repo, &["world", "push", "--force"]);
        let u = units(&v)[0].clone();
        (code, u["state"].as_str().unwrap().to_string(), u["applied"].as_u64().unwrap(), u["replacedWhole"] == true, v)
    };
    let (code, state, applied, whole, v) = push();
    assert_eq!((code, state.as_str(), applied, whole), (1, "failed", 1, false), "{v}");
    assert!(units(&v)[0]["error"].as_str().unwrap().contains("Workspace.Shelf.Opener is open in an editor in Studio; close it there"), "{v}");
    copy.lock().unwrap().open.clear();
    let (code, state, _, whole, v) = push();
    assert_eq!((code, state.as_str(), whole), (0, "pushed", true), "{v}");
    assert_eq!(copy.lock().unwrap().unit_bytes("shelf"), mains);
}

#[test]
fn a_land_that_replaces_leaves_live_in_mains_child_order() {
    let home = temp_home("land-order");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    {
        let mut p = copy.lock().unwrap();
        let shelf = p.at("Workspace.Shelf");
        for (n, name) in ["A", "B", "C"].into_iter().enumerate() {
            p.dom.insert(shelf, part(name, [n as f32, 8.0, 0.0], [10, 20, 30]));
        }
    }
    pull_and_commit(&r, &repo, "parts");
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");
    let names = |p: &Mutex<Place>| -> Vec<String> {
        let p = p.lock().unwrap();
        let s = p.at("Workspace.Shelf");
        p.dom.get_by_ref(s).unwrap().children().iter().map(|c| p.dom.get_by_ref(*c).unwrap().name.clone()).collect()
    };
    let mains = vec!["Generated", "Sign", "A", "B", "C"];
    assert_eq!(names(&shared), mains);
    // main changes B's class: only a replace delivers that, and a replace puts B last
    {
        let mut p = copy.lock().unwrap();
        let b = p.at("Workspace.Shelf.B");
        p.dom.get_by_ref_mut(b).unwrap().class = ustr("WedgePart");
    }
    pull_and_commit(&r, &repo, "wedge");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--dry-run"]);
    assert_eq!(code, 0, "{v}");
    let ops = unit_state(&v, "shelf")["ops"].to_string();
    assert!(ops.contains("replace Shelf.B") && ops.contains("put Shelf's children back in order"), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str(), u["applied"].as_u64()), (0, Some("merged"), Some(2)), "{v}");
    assert!(u["kept"].as_array().is_none_or(|k| k.is_empty()), "{v}");
    assert_eq!(names(&shared), mains, "B stayed last");
    {
        let p = shared.lock().unwrap();
        assert_eq!(p.dom.get_by_ref(p.at("Workspace.Shelf.B")).unwrap().class.as_str(), "WedgePart");
    }
    // nothing differs from main's file, child order included
    let main = gate::world::tree::Tree::read(&git_bytes(&repo, &["cat-file", "-p", "HEAD:world/units/shelf.rbxm"])).unwrap();
    let bytes = shared.lock().unwrap().unit_bytes("shelf");
    let live = gate::world::tree::Tree::read(&bytes).unwrap();
    let drift = gate::world::diff::changes(&main.pruned(), &live.pruned());
    assert!(drift.is_empty(), "{drift:?}");
    // a copy made from the shared place now pulls unchanged
    {
        let mut p = copy.lock().unwrap();
        let old = p.at("Workspace.Shelf");
        p.dom.destroy(old);
        let file: WeakDom = rbx_binary::from_reader(&bytes[..]).unwrap();
        let src = file.get_by_ref(file.root_ref()).unwrap().children()[0];
        let ws = p.at("Workspace");
        copy_in(&file, src, &mut p.dom, ws);
        // (a reference out of the unit serializes as nil: point it again, as the copy had it)
        let g = p.at("ReplicatedStorage.Generators.Shelf");
        p.set("Workspace.Shelf", "Generator", Variant::Ref(g));
    }
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("unchanged")), "{v}");
    assert_eq!(git(&repo, &["status", "--porcelain"]).trim(), "");
}

#[test]
fn a_skipped_order_op_lands_with_a_warning() {
    let home = temp_home("land-order-welded");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    {
        // C unanchored and welded to A: taking C out and back would let Studio move it
        let mut p = copy.lock().unwrap();
        let shelf = p.at("Workspace.Shelf");
        let a = p.dom.insert(shelf, part("A", [0.0, 8.0, 0.0], [10, 20, 30]));
        p.dom.insert(shelf, part("B", [1.0, 8.0, 0.0], [10, 20, 30]));
        let c = p.dom.insert(shelf, part("C", [2.0, 8.0, 0.0], [10, 20, 30]).with_property("Anchored", false));
        p.dom.insert(c, InstanceBuilder::new("WeldConstraint").with_name("Weld").with_property("Part0", c).with_property("Part1", a));
    }
    pull_and_commit(&r, &repo, "parts");
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");
    assert_eq!(shelf_names(&shared), ["Generated", "Sign", "A", "B", "C"]);
    // a replace puts B last; putting it back would move C, so the order stays as it is
    {
        let mut p = copy.lock().unwrap();
        let b = p.at("Workspace.Shelf.B");
        p.dom.get_by_ref_mut(b).unwrap().class = ustr("WedgePart");
    }
    pull_and_commit(&r, &repo, "wedge");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    let u = unit_state(&v, "shelf");
    assert_eq!((code, u["state"].as_str(), u["applied"].as_u64()), (0, Some("merged"), Some(2)), "{v}");
    let w = v["warnings"].to_string();
    assert!(w.contains("shelf: main's child order under Shelf wasn't put back (welded unanchored parts; child order left as is)"), "{v}");
    assert_eq!(shelf_names(&shared), ["Generated", "Sign", "A", "C", "B"], "nothing moved but the replace");
    let p = shared.lock().unwrap();
    assert_eq!(p.dom.get_by_ref(p.at("Workspace.Shelf.B")).unwrap().class.as_str(), "WedgePart");
}

#[test]
fn adopt_shared_takes_over_a_unit_no_land_put_there() {
    let home = temp_home("land-adopt");
    let (repo, r, _copy, _pa) = owned_shelf(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    // someone put a version of the shelf there by hand, and changed it
    {
        let mut p = shared.lock().unwrap();
        paste(&mut p, &repo, "shelf", "Workspace");
        p.set("Workspace.Shelf.Sign", "Anchored", Variant::Bool(false));
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    // without a landed record there is nothing to stamp in
    let (code, v, _) = cli(&r, &repo, &["world", "adopt", "shelf", "--shared"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("--code-only"), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init", "--code-only"]);
    assert_eq!(code, 0, "{v}");
    let (code, v, _) = cli(&r, &repo, &["world", "adopt", "shelf"]);
    assert_eq!(code, 1, "adopt without --shared: {v}");
    // adopted on a card branch: main can't land over it until the adopt commit is in main
    git(&repo, &["checkout", "-q", "-b", "card"]);
    let (code, v, _) = cli(&r, &repo, &["world", "adopt", "shelf", "--shared"]);
    assert_eq!(code, 0, "{v}");
    assert!(!v["warnings"].to_string().contains("can't tell whether"), "{v}");
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "main moves on"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(unit_state(&v, "shelf")["error"].as_str().unwrap().contains("main doesn't contain"), "{v}");
    {
        let p = shared.lock().unwrap();
        assert_eq!(p.dom.get_by_ref(p.at("Workspace.Shelf.Sign")).unwrap().properties.get(&ustr("Anchored")), Some(&Variant::Bool(false)), "main's older file went over the adopted unit");
    }
    git(&repo, &["merge", "-q", "--no-edit", "card"]);
    let stamp = &record(&attrs)["world"]["units"]["shelf"];
    assert_eq!(stamp["path"], "Workspace.Shelf", "{v}");
    assert_eq!(stamp["sha"].as_str().unwrap(), git(&repo, &["rev-parse", "card"]).trim());
    assert_eq!(stamp["blob"].as_str().unwrap(), git(&repo, &["rev-parse", "HEAD:world/units/shelf.rbxm"]).trim());
    assert!(git(&repo, &["log", "-1", "--format=%s", "card"]).contains("adopt shelf"));
    assert!(git(&repo, &["status", "--porcelain"]).trim().is_empty(), "adopt left changes uncommitted");
    // the place's version is main's now: the next land has nothing to do, and wrote nothing
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["world"]["pending"], json!([]), "{v}");
    let p = shared.lock().unwrap();
    assert_eq!(p.dom.get_by_ref(p.at("Workspace.Shelf.Sign")).unwrap().properties.get(&ustr("Anchored")), Some(&Variant::Bool(false)));
    drop(p);
    // adopting it again refuses: it is stamped
    let (code, v, _) = cli(&r, &repo, &["world", "adopt", "shelf", "--shared"]);
    assert_eq!(code, 2, "{v}");
}

/// A mesh made in the shared Studio and never uploaded serializes as None: the adopt is refused
/// with words, and nothing is marked, written, committed or stamped.
#[test]
fn adopt_shared_refuses_a_unit_whose_content_isnt_uploaded() {
    let home = temp_home("land-adopt-made");
    let (repo, r, _copy, _pa) = owned_shelf(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init", "--code-only"]);
    assert_eq!(code, 0, "{v}");
    let bowl = {
        let mut p = shared.lock().unwrap();
        // built by hand: no mark, no ids
        let ws = p.at("Workspace");
        let shelf = p.dom.insert(ws, InstanceBuilder::new("Folder").with_name("Shelf"));
        let bowl = p.dom.insert(shelf, InstanceBuilder::new("MeshPart").with_name("Bowl"));
        p.editable.insert(bowl, "MeshContent".into());
        bowl
    };
    let (before, head, rec) = (snapshot(&shared), git(&repo, &["rev-parse", "HEAD"]), record(&attrs));
    let (code, v, _) = cli(&r, &repo, &["world", "adopt", "shelf", "--shared"]);
    let e = v["error"].as_str().unwrap_or_default();
    assert!(code == 2 && e.contains("Object MeshContent at Shelf.Bowl") && e.contains("an adopt would write them empty") && e.contains("nothing was committed or stamped"), "{v}");
    assert!(snapshot(&shared) == before, "a refused adopt wrote into the shared place");
    assert_eq!((git(&repo, &["rev-parse", "HEAD"]), record(&attrs)), (head, rec));
    assert!(git(&repo, &["status", "--porcelain"]).trim().is_empty());
    assert!(!attrs.lock().unwrap().keys().any(|k| k.starts_with("GateLandLease_")), "the lease wasn't given back");
    // uploaded: adopted. A plugin that doesn't say it looks for such content: a warning says so
    {
        let mut p = shared.lock().unwrap();
        p.editable.remove(&bowl);
        p.no_order = true;
    }
    let (code, v, _) = cli(&r, &repo, &["world", "adopt", "shelf", "--shared"]);
    assert_eq!(code, 0, "{v}");
    assert!(v["warnings"].to_string().contains("can't tell whether the unit holds meshes or images"), "{v}");
}

/// Another module next to the shelf's generator (`ReplicatedStorage.Generators.<name>`).
fn add_module(p: &mut Place, name: &str) -> Ref {
    let gens = p.at("ReplicatedStorage.Generators");
    p.dom.insert(gens, InstanceBuilder::new("ModuleScript").with_name(name))
}

#[test]
fn references_out_of_a_unit_land_as_compare_and_swaps_and_clear() {
    let home = temp_home("land-refs");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = shared.lock().unwrap();
        add_generator(&mut p);
        add_module(&mut p, "Other");
        add_module(&mut p, "Third");
    }
    let other = add_module(&mut copy.lock().unwrap(), "Other");
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");
    // (a lock held through a whole assert would deadlock with gen's)
    let gen = |name: &str| p_at(&shared, &format!("ReplicatedStorage.Generators.{name}"));
    let generator = || ref_prop(&shared.lock().unwrap(), "Workspace.Shelf", "Generator");
    assert_eq!(generator(), gen("Shelf"));
    let stamp = record(&attrs)["world"]["units"]["shelf"].clone();

    // main points Generator at Other; a person points it at Third while the land runs (after
    // the plan's read): left as the person set it, contended, the old stamp stays
    copy.lock().unwrap().set("Workspace.Shelf", "Generator", Variant::Ref(other));
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "shelf"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["commit", "-qam", "generator other"]);
    shared.lock().unwrap().after_write.push(Box::new(|p: &mut Place| {
        let third = p.at("ReplicatedStorage.Generators.Third");
        p.set("Workspace.Shelf", "Generator", Variant::Ref(third));
    }));
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("contended")), "{v}");
    let c = &unit_state(&v, "shelf")["contended"][0];
    assert_eq!((c["prop"].as_str(), c["ours"].as_str(), c["now"].as_str()), (Some("Generator"), Some("ReplicatedStorage.Generators.Other"), Some("ReplicatedStorage.Generators.Third")), "{v}");
    assert_eq!(generator(), gen("Third"));
    assert_eq!(record(&attrs)["world"]["units"]["shelf"], stamp);
    // the next land shows the clash with three values
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    let c = &unit_state(&v, "shelf")["conflicts"][0];
    assert_eq!((c["base"].as_str(), c["ours"].as_str(), c["live"].as_str()), (Some("ReplicatedStorage.Generators.Shelf"), Some("ReplicatedStorage.Generators.Other"), Some("ReplicatedStorage.Generators.Third")), "{v}");
    let root = gid_at(&shared, "Workspace.Shelf");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--take-ours", &format!("shelf/{root}.Generator")]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(generator(), gen("Other"));

    // main clears it: cleared in the shared place too, and recorded so (the place's GateMinGate
    // still lets a gate older than the merge land: warned)
    attrs.lock().unwrap().insert("GateMinGate".into(), "0.5.0".into());
    copy.lock().unwrap().set("Workspace.Shelf", "Generator", Variant::Ref(Ref::none()));
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "shelf"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["commit", "-qam", "no generator"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert!(v["warnings"].to_string().contains("GateMinGate is 0.5.0") && v["warnings"].to_string().contains("--min-gate 0.6.0"), "{v}");
    assert!(generator().is_none(), "the cleared reference stayed");
    assert_eq!(record(&attrs)["world"]["units"]["shelf"]["refs"], json!([]), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v).len()), (0, 0), "{v}");
}

/// Main points references elsewhere, and what they pointed at changes in the same land: with the
/// code, or with another unit. Nobody's edit, so nothing clashes and nothing is left for later.
#[test]
fn a_reference_whose_old_target_goes_in_the_same_land_is_no_clash() {
    let home = temp_home("land-refs-old-target");
    let (repo, r, copy, shared, _attrs, _pa, _ps) = landed_wall(&home);
    let at = |path: &str| p_at(&shared, path);
    let named = |path: &str, prop: &str| ref_prop(&shared.lock().unwrap(), path, prop);
    let merged = |v: &Value, id: &str| unit_state(v, id)["state"] == "merged" && unit_state(v, id)["contended"].is_null();
    let pulled = |units: &[&str], what: &str| {
        let (code, v, _) = cli(&r, &repo, &[&["world", "pull"], units].concat());
        assert_eq!(code, 0, "{v}");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", what]);
    };
    // the wall goes on another generator, and the old one's module leaves with the code push
    let new = p_at(&copy, "ReplicatedStorage.Generators.New");
    copy.lock().unwrap().set("Workspace.Shelf.Wall", "Generator", Variant::Ref(new));
    pulled(&["shelf"], "wall on the new generator");
    shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| {
        let old = p.at("ReplicatedStorage.Generators.Old");
        p.dom.destroy(old);
    }));
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, merged(&v, "shelf")), (0, true), "{v}");
    assert_eq!(named("Workspace.Shelf.Wall", "Generator"), at("ReplicatedStorage.Generators.New"));

    // the board's link names the shelf's sign; main has it name a new part there instead, and the
    // sign goes to another path, or is replaced (`board` is written before `shelf`)
    add_board(&r, &repo, &copy);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "board")["state"].as_str()), (0, Some("inserted")), "{v}");
    let mut from = "Workspace.Shelf.Sign".to_string();
    for (n, what) in ["renamed", "moved", "replaced"].into_iter().enumerate() {
        assert_eq!(named("Workspace.Board.Link", "Value"), at(&from), "{what}");
        let to = {
            let mut p = copy.lock().unwrap();
            let old = p.at(&from);
            let (wall, shelf) = (p.at("Workspace.Shelf.Wall"), p.at("Workspace.Shelf"));
            match what {
                "renamed" => p.dom.get_by_ref_mut(old).unwrap().name = "OldSign".into(),
                "moved" => p.dom.transfer_within(old, wall),
                // (only a replace delivers another class)
                _ => p.dom.get_by_ref_mut(old).unwrap().class = ustr("WedgePart"),
            }
            let to = p.dom.insert(shelf, part(&format!("Next{n}"), [n as f32, 9.0, 0.0], [10, 20, 30]));
            p.set("Workspace.Board.Link", "Value", Variant::Ref(to));
            path_of(&p.dom, to)
        };
        pulled(&["shelf", "board"], what);
        let (code, v, _) = land(&r, &repo, "PC-A", &[]);
        assert_eq!((code, merged(&v, "board"), merged(&v, "shelf")), (0, true, true), "{what}: {v}");
        assert_eq!(named("Workspace.Board.Link", "Value"), at(&to), "{what}");
        from = to;
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v).len()), (0, 0), "{v}");
}

/// A landed shelf and, in the copy and on main, a board that needs it: what it holds beside
/// [`add_board`]'s is a `Mark` on the sign.
#[allow(clippy::type_complexity)]
fn shelf_and_board(home: &Path) -> (PathBuf, Running, Arc<Mutex<Place>>, Arc<Mutex<Place>>, Attrs, Plugin, Plugin) {
    let (repo, r, copy, pa) = owned_shelf(home);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!(code, 0, "{v}");
    add_board(&r, &repo, &copy);
    in_copy(&r, &repo, &copy, "mark", |p| {
        let (board, sign) = (p.at("Workspace.Board"), p.at("Workspace.Shelf.Sign"));
        p.dom.insert(board, InstanceBuilder::new("SelectionBox").with_name("Mark").with_property("Adornee", sign));
    });
    (repo, r, copy, shared, attrs, pa, ps)
}

/// `edit` in the copy, both units pulled and committed.
fn in_copy(r: &Running, repo: &Path, copy: &Mutex<Place>, what: &str, edit: impl FnOnce(&mut Place)) {
    edit(&mut copy.lock().unwrap());
    let (code, v, _) = cli(r, repo, &["world", "pull", "shelf", "board"]);
    assert_eq!(code, 0, "{what}: {v}");
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", what]);
}

/// Main adds a part `Next<n>` to the shelf, and `edit` has the board need it: its path.
fn board_needs(r: &Running, repo: &Path, copy: &Mutex<Place>, n: usize, edit: impl FnOnce(&mut Place, Ref)) -> String {
    in_copy(r, repo, copy, &format!("next {n}"), |p| {
        let shelf = p.at("Workspace.Shelf");
        let to = p.dom.insert(shelf, part(&format!("Next{n}"), [n as f32, 9.0, 0.0], [10, 20, 30]));
        edit(p, to);
        p.set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(n as u8, 0, 0)));
    });
    format!("Workspace.Shelf.Next{n}")
}

/// `gate land --partial` with `args` while a person's clash keeps the shelf out: the board's row.
fn land_without_shelf(r: &Running, repo: &Path, shared: &Mutex<Place>, args: &[&str]) -> Value {
    let was = sign_color(shared);
    shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(99, 0, 0)));
    let (code, v, _) = land(r, repo, "PC-A", &[&["--partial"], args].concat());
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", was);
    unit_state(&v, "board").clone()
}

/// The path of what a reference names, `(gone)` when that was destroyed.
fn names(p: &Mutex<Place>, path: &str, prop: &str) -> Option<String> {
    let p = p.lock().unwrap();
    let t = ref_prop(&p, path, prop);
    t.is_some().then(|| if p.dom.get_by_ref(t).is_some() { path_of(&p.dom, t) } else { "(gone)".into() })
}

/// Another class for the board's mark: a land replaces it, and the new one comes with no reference.
fn swap_mark(p: &mut Place) {
    let mark = p.at("Workspace.Board.Mark");
    let i = p.dom.get_by_ref_mut(mark).unwrap();
    i.class = ustr(if i.class == "Highlight" { "SelectionBox" } else { "Highlight" });
}

/// What a reference or a weld names comes with a unit that doesn't go in, or goes in after the one
/// that needs it: that one's stamp says what it lacks, and the next land finishes it.
#[test]
fn a_reference_to_what_isnt_in_yet_is_pointed_by_the_next_land() {
    let home = temp_home("land-refs-not-in");
    let (repo, r, copy, shared, attrs, _pa, _ps) = shelf_and_board(&home);
    let stamp = || record(&attrs)["world"]["units"]["board"].clone();
    let welds = || {
        let p = shared.lock().unwrap();
        resolve_path(&p.dom, "Workspace.Board.Plank").map_or(0, |plank| p.dom.get_by_ref(plank).unwrap().children().len())
    };
    let mut link = None;
    for (n, case) in ["new unit", "in place", "after a second job", "contended"].into_iter().enumerate() {
        let next = board_needs(&r, &repo, &copy, n, |p, to| {
            let (plank, sign) = (p.at("Workspace.Board.Plank"), p.at("Workspace.Shelf.Sign"));
            p.dom.insert(plank, InstanceBuilder::new("Weld").with_name(format!("Weld{n}")).with_property("Part0", plank).with_property("Part1", to));
            p.set("Workspace.Board.Mark", "Adornee", Variant::Ref(to));
            swap_mark(p);
            p.set("Workspace.Board.Link", "Value", Variant::Ref(if case == "contended" { sign } else { to }));
        });
        let old = stamp();
        let board = if case == "after a second job" {
            // the shelf changes between gate's read and its write, so it goes in after the board
            shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| p.set("Workspace.Shelf.Sign", "Transparency", Variant::Float32(0.5))));
            let (code, v, _) = land(&r, &repo, "PC-A", &[]);
            assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("merged")), "{v}");
            assert!(v["error"].as_str().unwrap().ends_with("the next land finishes the unfinished"), "{v}");
            unit_state(&v, "board").clone()
        } else {
            if case == "contended" {
                shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| {
                    let shelf = p.at("Workspace.Shelf");
                    p.set("Workspace.Board.Link", "Value", Variant::Ref(shelf));
                }));
            }
            land_without_shelf(&r, &repo, &shared, &[])
        };
        let mut lacks = vec![
            format!("Board.Mark.Adornee couldn't be pointed at {next} (unit shelf wasn't in yet)"),
            format!("Board.Plank.Weld{n} couldn't be joined to {next} (unit shelf wasn't in yet)"),
        ];
        let mut stamped = stamp();
        let left = stamped["left"].take();
        stamped.as_object_mut().unwrap().remove("left");
        if case == "contended" {
            // (its old stamp stays, but for what the place holds in the new mark)
            assert_eq!((board["state"].as_str(), &stamped), (Some("contended"), &old), "{case}: {board}");
            let was = p_at(&shared, link.as_deref().unwrap());
            shared.lock().unwrap().set("Workspace.Board.Link", "Value", Variant::Ref(was));
        } else {
            lacks.insert(0, format!("Board.Link.Value couldn't be pointed at {next} (unit shelf wasn't in yet)"));
            let landed = if n == 0 { "inserted" } else { "merged" };
            assert_eq!((board["state"].as_str(), board["landed"].as_str(), stamped["sha"].as_str()), (Some("unfinished"), Some(landed), Some(git(&repo, &["rev-parse", "HEAD"]).trim())), "{case}: {board}");
            assert!(board["error"].as_str().unwrap().contains(" (unit shelf wasn't in yet), and 2 more (under left)"), "{case}: {board}");
        }
        let mut said: Vec<&str> = board["left"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).collect();
        said.sort_unstable();
        assert_eq!(said, lacks, "{case}: {board}");
        assert_eq!((left["refs"].as_array().unwrap().len(), left["joints"].as_array().unwrap().len()), (lacks.len() - 1, 1), "{case}: {left}");
        assert_eq!((names(&shared, "Workspace.Board.Link", "Value"), names(&shared, "Workspace.Board.Mark", "Adornee"), welds()), (link.clone(), None, n), "{case}");

        let (code, v, _) = land(&r, &repo, "PC-A", &["--dry-run"]);
        let finishes = unit_state(&v, "board")["finishes"].as_array().unwrap_or_else(|| panic!("{case}: {v}")).len();
        assert_eq!((code, finishes), (0, lacks.len()), "{case}: {v}");
        let (code, v, _) = land(&r, &repo, "PC-A", &[]);
        assert_eq!((code, unit_state(&v, "board")["state"].as_str(), stamp()["left"].is_null()), (0, Some("merged"), true), "{case}: {v}");
        link = Some(if case == "contended" { "Workspace.Shelf.Sign".into() } else { next.clone() });
        assert_eq!((names(&shared, "Workspace.Board.Link", "Value"), names(&shared, "Workspace.Board.Mark", "Adornee"), welds()), (link.clone(), Some(next), n + 1), "{case}: {v}");
        let (code, v, _) = land(&r, &repo, "PC-A", &[]);
        assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{case}: {v}");
    }
}

/// What a person does to a unit a land left unfinished is theirs, as after any other land.
#[test]
fn a_persons_edit_to_an_unfinished_unit_stays() {
    let home = temp_home("land-unfinished-edits");
    let (repo, r, copy, shared, attrs, _pa, _ps) = shelf_and_board(&home);
    let link = || names(&shared, "Workspace.Board.Link", "Value");
    for (n, case) in ["recoloured", "pointed elsewhere", "mark cleared", "deleted", "dropped by main"].into_iter().enumerate() {
        let next = board_needs(&r, &repo, &copy, n, |p, to| {
            p.set("Workspace.Board.Link", "Value", Variant::Ref(to));
            if case == "mark cleared" {
                swap_mark(p);
            }
        });
        let board = land_without_shelf(&r, &repo, &shared, &[]);
        assert_eq!(board["state"], "unfinished", "{case}: {board}");
        // (cleared the round before; that board is deleted and comes back whole)
        assert_eq!(names(&shared, "Workspace.Board.Mark", "Adornee").as_deref(), (case != "deleted").then_some("Workspace.Shelf.Sign"), "{case}");
        let theirs = Variant::Color3uint8(Color3uint8::new(7, 7, 7));
        {
            let mut p = shared.lock().unwrap();
            let (board, sign) = (p.at("Workspace.Board"), p.at("Workspace.Shelf.Sign"));
            match case {
                "recoloured" => p.set("Workspace.Board.Plank", "Color", theirs.clone()),
                "pointed elsewhere" => p.set("Workspace.Board.Link", "Value", Variant::Ref(sign)),
                "mark cleared" => p.set("Workspace.Board.Mark", "Adornee", Variant::Ref(Ref::none())),
                "deleted" => p.dom.destroy(board),
                _ => {}
            }
        }
        if case == "dropped by main" {
            let decl = std::fs::read_to_string(repo.join("world/units.json")).unwrap();
            let mut units: Vec<Value> = serde_json::from_str(&decl).unwrap();
            units.retain(|u| u["id"] != "board");
            std::fs::write(repo.join("world/units.json"), serde_json::to_string_pretty(&units).unwrap()).unwrap();
            git(&repo, &["rm", "-q", "world/units/board.rbxm", "world/units/board.refs.json"]);
            git(&repo, &["commit", "-qam", case]);
            // nobody's edit: the link names what it did before that land
            let (code, v, _) = land(&r, &repo, "PC-A", &[]);
            let row = &v["world"]["retirements"][0];
            assert_eq!((code, row["status"].as_str(), row["reason"].as_str()), (2, Some("unchanged"), Some("choose --preserve-unit board or --remove-unit board")), "{v}");
            break;
        }
        let (code, v, _) = land(&r, &repo, "PC-A", &[]);
        let board = unit_state(&v, "board");
        if case == "pointed elsewhere" {
            // main and the person both want something else than what was there
            let clash = &board["conflicts"][0];
            assert_eq!((code, board["state"].as_str(), clash["ours"].as_str(), clash["live"].as_str()), (2, Some("refused"), Some(next.as_str()), Some("Workspace.Shelf.Sign")), "{v}");
            let (code, v, _) = land(&r, &repo, "PC-A", &["--take-ours", &format!("board/{}.Value", clash["gid"].as_str().unwrap())]);
            assert_eq!((code, link()), (0, Some(next)), "{v}");
        } else if case == "deleted" {
            assert_eq!((code, board["state"].as_str(), resolve_path(&shared.lock().unwrap().dom, "Workspace.Board").is_none()), (0, Some("deleted"), true), "{v}");
            let (code, v, _) = land(&r, &repo, "PC-A", &[]);
            assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
            let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "board"]);
            assert_eq!((code, link()), (0, Some(next)), "{v}");
        } else {
            assert_eq!((code, board["state"].as_str(), link()), (0, Some("merged"), Some(next)), "{case}: {v}");
        }
        if case == "mark cleared" {
            assert_eq!(names(&shared, "Workspace.Board.Mark", "Adornee"), None, "{v}");
        }
        assert!(record(&attrs)["world"]["units"]["board"]["left"].is_null(), "{case}");
        if n < 3 {
            assert_eq!(prop_at(&shared, "Workspace.Board.Plank", "Color"), Some(theirs), "{case}: {v}");
        }
    }
}

/// `--replace` brings a unit back before the one it needs: the land that brings that one finishes it.
#[test]
fn a_unit_brought_back_before_the_one_it_needs_is_finished_later() {
    let home = temp_home("land-back-first");
    let (repo, r, copy, shared, _attrs, _pa, _ps) = shelf_and_board(&home);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!(code, 0, "{v}");
    sign_change(&r, &repo, &copy, [1, 2, 3]);
    {
        let mut p = shared.lock().unwrap();
        for path in ["Workspace.Board", "Workspace.Shelf"] {
            let gone = p.at(path);
            p.dom.destroy(gone);
        }
    }
    let link = || names(&shared, "Workspace.Board.Link", "Value");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--partial", "--replace", "board"]);
    assert_eq!((code, unit_state(&v, "board")["state"].as_str(), unit_state(&v, "shelf")["state"].as_str(), link()), (2, Some("unfinished"), Some("refused"), None), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "shelf"]);
    assert_eq!((code, unit_state(&v, "board")["state"].as_str(), link().as_deref()), (0, Some("merged"), Some("Workspace.Shelf.Sign")), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
}

/// `--replace` finishes a unit that lacks only a weld, though its content is main's already.
#[test]
fn a_replace_brings_the_weld_a_land_left_out() {
    let home = temp_home("land-replace-weld");
    let (repo, r, copy, shared, attrs, _pa, _ps) = shelf_and_board(&home);
    let next = board_needs(&r, &repo, &copy, 0, |p, to| {
        let plank = p.at("Workspace.Board.Plank");
        p.dom.insert(plank, InstanceBuilder::new("Weld").with_name("Weld").with_property("Part0", plank).with_property("Part1", to));
    });
    let board = land_without_shelf(&r, &repo, &shared, &[]);
    let lacks = json!([format!("Board.Plank.Weld couldn't be joined to {next} (unit shelf wasn't in yet)")]);
    assert_eq!((&board["state"], &board["left"]), (&json!("unfinished"), &lacks), "{board}");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "board"]);
    assert_eq!((code, unit_state(&v, "board")["state"].as_str()), (0, Some("replaced")), "{v}");
    assert_eq!(names(&shared, "Workspace.Board.Plank.Weld", "Part1"), Some(next), "{v}");
    assert!(record(&attrs)["world"]["units"]["board"]["left"].is_null());
}

/// What the reference named until now goes by another name in the same land: the next land merges
/// from what the place holds, which main never had there.
#[test]
fn an_unfinished_reference_merges_from_what_the_place_holds() {
    let home = temp_home("land-left-base");
    let (repo, r, copy, shared, attrs, _pa, _ps) = shelf_and_board(&home);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!(code, 0, "{v}");
    {
        let mut p = copy.lock().unwrap();
        let ws = p.at("Workspace");
        p.dom.insert(ws, InstanceBuilder::new("Model").with_name("Fence"));
    }
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Fence", "--owned"]);
    assert_eq!(code, 0, "{v}");
    {
        let mut p = copy.lock().unwrap();
        let (fence, sign) = (p.at("Workspace.Fence"), p.at("Workspace.Shelf.Sign"));
        let post = p.dom.insert(fence, part("Gatepost", [9.0, 0.5, 0.0], [10, 10, 10]));
        p.dom.get_by_ref_mut(sign).unwrap().name = "Pole".into();
        p.set("Workspace.Board.Link", "Value", Variant::Ref(post));
    }
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "fence"]);
    assert_eq!(code, 0, "{v}");
    in_copy(&r, &repo, &copy, "fence", |_| {});
    // (something else stands where the fence goes)
    let other = {
        let mut p = shared.lock().unwrap();
        let ws = p.at("Workspace");
        p.dom.insert(ws, InstanceBuilder::new("Folder").with_name("Fence"))
    };
    let link = || names(&shared, "Workspace.Board.Link", "Value");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--partial"]);
    let state = |id: &str| unit_state(&v, id)["state"].as_str().unwrap();
    assert_eq!((code, state("board"), state("shelf"), state("fence"), link().as_deref()), (2, "unfinished", "merged", "refused", Some("Workspace.Shelf.Pole")), "{v}");
    let left = record(&attrs)["world"]["units"]["board"]["left"].clone();
    assert_eq!((left["refs"][0]["target"].as_str(), left["joints"].is_null()), (Some("Workspace.Shelf.Pole"), true), "{left}");
    shared.lock().unwrap().dom.destroy(other);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "board")["state"].as_str(), link().as_deref()), (0, Some("merged"), Some("Workspace.Fence.Gatepost")), "{v}");
}

/// Nothing says a land left something undone where a person cleared it: it stays cleared, in what
/// main took from them and in a unit without a stamp at its path.
#[test]
fn what_a_person_cleared_stays_cleared() {
    let home = temp_home("land-cleared");
    let (repo, r, copy, shared, _attrs, _pa, _ps) = shelf_and_board(&home);
    in_copy(&r, &repo, &copy, "weld", |p| {
        let (plank, sign) = (p.at("Workspace.Board.Plank"), p.at("Workspace.Shelf.Sign"));
        p.dom.insert(plank, InstanceBuilder::new("Weld").with_name("Weld").with_property("Part0", plank).with_property("Part1", sign));
    });
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, names(&shared, "Workspace.Board.Mark", "Adornee").as_deref()), (0, Some("Workspace.Shelf.Sign")), "{v}");
    // main takes the mark they made in place of its own; meanwhile they cleared it
    swap_mark(&mut shared.lock().unwrap());
    let (code, v, _) = cli_env(&r, &repo, &["world", "pull", "board", "--from", "shared"], &[("GATE_MACHINE", "PC-A")]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "their mark"]);
    shared.lock().unwrap().set("Workspace.Board.Mark", "Adornee", Variant::Ref(Ref::none()));
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "board")["state"].as_str(), names(&shared, "Workspace.Board.Mark", "Adornee")), (0, Some("alreadyThere"), None), "{v}");
    // they move the board, with its link cleared and its weld gone, and main declares it there
    {
        let mut p = shared.lock().unwrap();
        p.set("Workspace.Board.Link", "Value", Variant::Ref(Ref::none()));
        let (ws, board, weld) = (p.at("Workspace"), p.at("Workspace.Board"), p.at("Workspace.Board.Plank.Weld"));
        p.dom.destroy(weld);
        let zone = p.dom.insert(ws, InstanceBuilder::new("Folder").with_name("Zone"));
        p.dom.transfer_within(board, zone);
    }
    let decl = std::fs::read_to_string(repo.join("world/units.json")).unwrap();
    std::fs::write(repo.join("world/units.json"), decl.replace("Workspace.Board", "Workspace.Zone.Board")).unwrap();
    git(&repo, &["commit", "-qam", "moved"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "board")["state"].as_str(), names(&shared, "Workspace.Zone.Board.Link", "Value")), (0, Some("alreadyThere"), None), "{v}");
    assert!(resolve_path(&shared.lock().unwrap().dom, "Workspace.Zone.Board.Plank.Weld").is_none(), "{v}");
}

// ---------------------------------------------------------------------------------------------
// model files and localization tables (protocol 11, design models.md section 4)

/// A model file: a Model (named `Whatever` in the file: gate names it after the file) holding a
/// Part `Board` of `color` and a Script.
#[test]
fn a_landed_generators_own_attributes_dont_clash_with_mains_delete() {
    let home = temp_home("land-generated-attrs");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let wall_source = |text: &str, what: &str| {
        std::fs::write(repo.join("out/Wall.luau"), format!("return {{ Attributes = {{ {text} }} }}\n")).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", what]);
    };
    wall_source("RibPitch = 1", "wall generator");
    {
        let mut p = copy.lock().unwrap();
        let g = add_module(&mut p, "Wall");
        let shelf = p.at("Workspace.Shelf");
        let wall = p.dom.insert(shelf, InstanceBuilder::new("ProceduralModel").with_name("Wall").with_property("Generator", g));
        set_attr(&mut p.dom, wall, "RibPitch", Some(Variant::Float64(1.0)));
    }
    pull_and_commit(&r, &repo, "wall");
    let shared = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = shared.lock().unwrap();
        add_generator(&mut p);
        add_module(&mut p, "Wall");
    }
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");

    // a landed change to the generator: Studio swaps the attributes on the live wall
    wall_source("PanelWidth = 2.6", "panels");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!(code, 0, "{v}");
    let panel = |w: f64| {
        let mut p = shared.lock().unwrap();
        let wall = p.at("Workspace.Shelf.Wall");
        set_attr(&mut p.dom, wall, "RibPitch", None);
        set_attr(&mut p.dom, wall, "PanelWidth", Some(Variant::Float64(w)));
    };

    // main deletes the wall: a person's own value still refuses, the generator's doesn't
    {
        let mut p = copy.lock().unwrap();
        let wall = p.at("Workspace.Shelf.Wall");
        p.dom.destroy(wall);
    }
    pull_and_commit(&r, &repo, "no wall");
    panel(3.0);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    let text = unit_state(&v, "shelf")["conflicts"].to_string();
    assert!(text.contains("PanelWidth") && !text.contains("RibPitch"), "{v}");
    panel(2.6);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert!(children_named(&shared, "Workspace.Shelf", "Wall").is_empty());
}

#[test]
fn main_sets_an_attribute_a_landed_generator_added_live() {
    let home = temp_home("land-generated-sets");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let wall_source = |text: &str, what: &str| {
        std::fs::write(repo.join("out/Wall.luau"), format!("return {{ Attributes = {{ {text} }} }}
")).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", what]);
    };
    wall_source("RibPitch = 1", "wall generator");
    {
        let mut p = copy.lock().unwrap();
        let g = add_module(&mut p, "Wall");
        let shelf = p.at("Workspace.Shelf");
        let wall = p.dom.insert(shelf, InstanceBuilder::new("ProceduralModel").with_name("Wall").with_property("Generator", g));
        set_attr(&mut p.dom, wall, "RibPitch", Some(Variant::Float64(1.0)));
    }
    pull_and_commit(&r, &repo, "wall");
    let shared = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = shared.lock().unwrap();
        add_generator(&mut p);
        add_module(&mut p, "Wall");
    }
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");

    // a landed change to the generator: Studio swaps the attributes on the live wall
    wall_source("PanelWidth = 2.6", "panels");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!(code, 0, "{v}");
    let panel = |w: f64| {
        let mut p = shared.lock().unwrap();
        let wall = p.at("Workspace.Shelf.Wall");
        set_attr(&mut p.dom, wall, "RibPitch", None);
        set_attr(&mut p.dom, wall, "PanelWidth", Some(Variant::Float64(w)));
    };

    // main sets the new attribute: a person's own value still refuses, the generator's doesn't
    {
        let mut p = copy.lock().unwrap();
        let wall = p.at("Workspace.Shelf.Wall");
        set_attr(&mut p.dom, wall, "RibPitch", None);
        set_attr(&mut p.dom, wall, "PanelWidth", Some(Variant::Float64(6.0)));
    }
    pull_and_commit(&r, &repo, "wider panels");
    panel(3.0);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    let text = unit_state(&v, "shelf")["conflicts"].to_string();
    assert!(text.contains("PanelWidth") && !text.contains("RibPitch"), "{v}");
    panel(2.6);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    let p = shared.lock().unwrap();
    let wall = p.at("Workspace.Shelf.Wall");
    assert_eq!(attrs_of(&p.dom, wall).get("PanelWidth"), Some(&Variant::Float64(6.0)));
}

#[test]
fn a_generator_this_land_changes_doesnt_clash_with_itself() {
    let home = temp_home("land-generator-same-land");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    let wall_source = |text: &str| std::fs::write(repo.join("out/Wall.luau"), format!("-- Wall: Width: how wide each panel is\nreturn {{ Attributes = {{ {text} }} }}\n")).unwrap();
    wall_source("RibPitch = 1");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "wall generator"]);
    {
        let mut p = copy.lock().unwrap();
        let g = add_module(&mut p, "Wall");
        let shelf = p.at("Workspace.Shelf");
        let wall = p.dom.insert(shelf, InstanceBuilder::new("ProceduralModel").with_name("Wall").with_property("Generator", g));
        set_attr(&mut p.dom, wall, "RibPitch", Some(Variant::Float64(1.0)));
    }
    pull_and_commit(&r, &repo, "wall");
    let shared = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = shared.lock().unwrap();
        add_generator(&mut p);
        add_module(&mut p, "Wall");
    }
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");

    // one commit changes the generator (a comment names the new attribute with a colon) and
    // sets the new attribute on the wall
    wall_source("Width = 2.6");
    {
        let mut p = copy.lock().unwrap();
        let wall = p.at("Workspace.Shelf.Wall");
        set_attr(&mut p.dom, wall, "RibPitch", None);
        set_attr(&mut p.dom, wall, "Width", Some(Variant::Float64(6.0)));
    }
    pull_and_commit(&r, &repo, "wider panels");
    // the land's code push makes Studio swap the live wall's attributes before the units are written
    shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| {
        let wall = p.at("Workspace.Shelf.Wall");
        set_attr(&mut p.dom, wall, "RibPitch", None);
        set_attr(&mut p.dom, wall, "Width", Some(Variant::Float64(2.6)));
    }));
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    let p = shared.lock().unwrap();
    let wall = p.at("Workspace.Shelf.Wall");
    assert_eq!(attrs_of(&p.dom, wall).get("Width"), Some(&Variant::Float64(6.0)));
    assert_eq!(attrs_of(&p.dom, wall).get("RibPitch"), None);
}

/// A shelf whose ProceduralModel `Wall` has Generator `ReplicatedStorage.Generators.Old` and a
/// `Wear` of 0.25, landed (`--init`) into a shared place that has the modules `Old` and `New`.
#[allow(clippy::type_complexity)]
fn landed_wall(home: &Path) -> (PathBuf, Running, Arc<Mutex<Place>>, Arc<Mutex<Place>>, Attrs, Plugin, Plugin) {
    let (repo, r, copy, pa) = owned_shelf(home);
    {
        let mut p = copy.lock().unwrap();
        let old = add_module(&mut p, "Old");
        add_module(&mut p, "New");
        let shelf = p.at("Workspace.Shelf");
        let wall = p.dom.insert(shelf, InstanceBuilder::new("ProceduralModel").with_name("Wall").with_property("Generator", old));
        set_attr(&mut p.dom, wall, "Wear", Some(Variant::Float64(0.25)));
    }
    pull_and_commit(&r, &repo, "wall");
    let shared = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = shared.lock().unwrap();
        add_generator(&mut p);
        add_module(&mut p, "Old");
        add_module(&mut p, "New");
    }
    let attrs: Attrs = Arc::default();
    let ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");
    (repo, r, copy, shared, attrs, pa, ps)
}

/// In the copy: the wall's Generator moves to `New` and (with `drop`) its `Wear` goes; pulled
/// and committed.
fn switch_wall(r: &Running, repo: &Path, copy: &Mutex<Place>, drop: bool) {
    {
        let mut p = copy.lock().unwrap();
        let new = p.at("ReplicatedStorage.Generators.New");
        let wall = p.at("Workspace.Shelf.Wall");
        p.dom.get_by_ref_mut(wall).unwrap().properties.insert(ustr("Generator"), Variant::Ref(new));
        if drop {
            set_attr(&mut p.dom, wall, "Wear", None);
        }
    }
    pull_and_commit(r, repo, "wall on the new generator");
}

fn wear(p: &Mutex<Place>) -> Option<Variant> {
    let p = p.lock().unwrap();
    attrs_of(&p.dom, p.at("Workspace.Shelf.Wall")).get("Wear").cloned()
}

/// Studio's rule in the shared place: `Old` declares `Wear` (default 0.15).
fn old_declares_wear(p: &Mutex<Place>) {
    p.lock().unwrap().declares.push(("ReplicatedStorage.Generators.Old".into(), "Wear".into(), Variant::Float64(0.15)));
}

#[test]
fn a_generator_switch_drops_the_old_generators_attribute_in_one_land() {
    let home = temp_home("land-generator-switch");
    let (repo, r, copy, shared, attrs, _pa, _ps) = landed_wall(&home);
    old_declares_wear(&shared);
    switch_wall(&r, &repo, &copy, true);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert!(unit_state(&v, "shelf")["contended"].is_null(), "{v}");
    assert_eq!(wear(&shared), None, "the old generator's Wear stayed");
    let new = p_at(&shared, "ReplicatedStorage.Generators.New");
    assert_eq!(ref_prop(&shared.lock().unwrap(), "Workspace.Shelf.Wall", "Generator"), new);
    // the stamp is the settled state: no later land sees an edit
    let settled = gate::world::tree::Tree::read(&shared.lock().unwrap().unit_bytes("shelf")).unwrap().fingerprint();
    assert_eq!(record(&attrs)["world"]["units"]["shelf"]["fp"].as_str(), Some(settled.as_str()), "{v}");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v).len()), (0, 0), "{v}");
}

#[test]
fn a_removal_on_a_model_whose_generator_stays_is_not_held_back() {
    let home = temp_home("land-generator-stays");
    let (repo, r, copy, shared, _attrs, _pa, _ps) = landed_wall(&home);
    {
        let mut p = copy.lock().unwrap();
        let wall = p.at("Workspace.Shelf.Wall");
        set_attr(&mut p.dom, wall, "Wear", None);
    }
    pull_and_commit(&r, &repo, "no wear");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(wear(&shared), None);
    // written in the first pass: `~written` has it gone already
    let written = shared.lock().unwrap().written["shelf"].clone();
    let t = gate::world::tree::Tree::read(&written).unwrap();
    let wall = t.nodes.iter().find(|n| n.name == "Wall").unwrap();
    assert!(!wall.attrs.contains_key("Wear"), "{:?}", wall.attrs);
}

#[test]
fn a_person_edit_during_the_settle_is_not_stamped_by_a_late_removal() {
    let home = temp_home("land-generator-edit");
    let (repo, r, copy, shared, attrs, _pa, _ps) = landed_wall(&home);
    old_declares_wear(&shared);
    let stamp = record(&attrs)["world"]["units"]["shelf"].clone();
    switch_wall(&r, &repo, &copy, true);
    // a person sets Wear between the passes: the held removal's compare-and-swap fails
    shared.lock().unwrap().after_write.push(Box::new(|p: &mut Place| {
        let wall = p.at("Workspace.Shelf.Wall");
        set_attr(&mut p.dom, wall, "Wear", Some(Variant::Float64(0.5)));
    }));
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("notApplied")), "{v}");
    assert!(unit_state(&v, "shelf")["failed"].to_string().contains("attribute changed meanwhile"), "{v}");
    assert_eq!(wear(&shared), Some(Variant::Float64(0.5)), "the person's edit was overwritten");
    assert_eq!(record(&attrs)["world"]["units"]["shelf"], stamp, "{v}");
}

#[test]
fn a_stale_old_generator_value_still_clashes() {
    let home = temp_home("land-generator-stale");
    let (repo, r, copy, shared, _attrs, _pa, _ps) = landed_wall(&home);
    old_declares_wear(&shared);
    // live: switched in Studio, Wear left at the old generator's default
    {
        let mut p = shared.lock().unwrap();
        let new = p.at("ReplicatedStorage.Generators.New");
        let wall = p.at("Workspace.Shelf.Wall");
        p.dom.get_by_ref_mut(wall).unwrap().properties.insert(ustr("Generator"), Variant::Ref(new));
        set_attr(&mut p.dom, wall, "Wear", Some(Variant::Float64(0.15)));
    }
    switch_wall(&r, &repo, &copy, true);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    let c = &unit_state(&v, "shelf")["conflicts"];
    assert!(c.to_string().contains("@Wear: base 0.25"), "{v}");
    let wall = gid_at(&shared, "Workspace.Shelf.Wall");
    let (code, v, _) = land(&r, &repo, "PC-A", &["--take-ours", &format!("shelf/{wall}.@Wear")]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(wear(&shared), None);
}

fn shelf_rbxm(color: [u8; 3]) -> Vec<u8> {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let top = dom.root_ref();
    let m = dom.insert(top, InstanceBuilder::new("Model").with_name("Whatever"));
    dom.insert(m, part("Board", [0.0, 1.0, 0.0], color));
    dom.insert(m, InstanceBuilder::new("Script").with_name("Spin").with_property("Source", "print('spin')"));
    let mut out = vec![];
    rbx_binary::to_writer(&mut out, &dom, &[m]).unwrap();
    out
}

/// An XML model file: one Part.
fn sign_rbxmx() -> Vec<u8> {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let top = dom.root_ref();
    let s = dom.insert(top, InstanceBuilder::new("Part").with_name("Sign").with_property("Anchored", true));
    let mut out = vec![];
    rbx_xml::to_writer_default(&mut out, &dom, &[s]).unwrap();
    out
}

/// A repo on `main` whose project maps `out` to ReplicatedStorage.TS, with `out/A.luau` and
/// `files` (path under `out`, bytes), committed.
fn models_repo(home: &Path, files: &[(&str, Vec<u8>)]) -> (PathBuf, PathBuf) {
    let wt = home.join("repo");
    std::fs::create_dir_all(wt.join("out")).unwrap();
    git(&wt, &["init", "-q", "-b", "main"]);
    set_test_config(&wt, "false");
    std::fs::write(
        wt.join("default.project.json"),
        r#"{"name":"t","servePlaceIds":[1],"tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}}}}"#,
    )
    .unwrap();
    std::fs::write(wt.join("out/A.luau"), "return 'a'\n").unwrap();
    for (f, b) in files {
        let p = wt.join("out").join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b).unwrap();
    }
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "init"]);
    let top = gate::copies::worktree_of(&wt).0.unwrap();
    let project = top.join("default.project.json");
    (top, project)
}

/// A reporting copy `a` of the repo's place, its plugin running.
fn models_copy(home: &Path, files: &[(&str, Vec<u8>)]) -> (PathBuf, Running, Arc<Mutex<Place>>, String, Plugin) {
    let (repo, project) = models_repo(home, files);
    register(&Copies::new(&home.join(".gate")), "a", Some(&repo));
    let r = start(home, &project);
    let place = Arc::new(Mutex::new(Place::reporting()));
    let s = connect(&r, "a", &["world"]);
    let plugin = Plugin::run(&r.base, &s, place.clone());
    (repo, r, place, s, plugin)
}

fn gate_model(p: &Mutex<Place>, path: &str) -> gate::models::Stamp {
    let p = p.lock().unwrap();
    let raw = attr_str(&p.dom, p.at(path), "GateModel").unwrap_or_else(|| panic!("{path} carries no GateModel"));
    gate::models::parse_stamp(&raw).unwrap()
}

fn color_of(p: &Mutex<Place>, path: &str) -> Variant {
    let p = p.lock().unwrap();
    p.dom.get_by_ref(p.at(path)).unwrap().properties.get(&ustr("Color")).cloned().unwrap()
}

fn rgb(c: [u8; 3]) -> Variant {
    Variant::Color3uint8(Color3uint8::new(c[0], c[1], c[2]))
}

fn exists(p: &Mutex<Place>, path: &str) -> bool {
    resolve_path(&p.lock().unwrap().dom, path).is_some()
}

#[test]
fn models_reach_a_copy_whole_and_an_unchanged_file_writes_nothing() {
    let home = temp_home("models");
    let shelf = shelf_rbxm([200, 0, 0]);
    let sign = sign_rbxmx();
    let (repo, r, place, _s, _pa) = models_copy(&home, &[("Props/Shelf.rbxm", shelf.clone()), ("Sign.rbxmx", sign.clone())]);
    let (code, v, err) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["modelReads"], 2, "{v}");
    assert_eq!(v["warnings"], json!([]), "{v}");
    {
        let p = place.lock().unwrap();
        let s = p.at("ReplicatedStorage.TS.Props.Shelf");
        assert_eq!(p.dom.get_by_ref(s).unwrap().class, "Model");
        assert!(resolve_path(&p.dom, "ReplicatedStorage.TS.Props.Shelf.Board").is_some());
        assert_eq!(p.dom.get_by_ref(p.at("ReplicatedStorage.TS.Sign")).unwrap().class, "Part");
    }
    for (path, file) in [("ReplicatedStorage.TS.Props.Shelf", &shelf), ("ReplicatedStorage.TS.Sign", &sign)] {
        let st = gate_model(&place, path);
        assert_eq!(st.blob, gate::deliver::hash_bytes(file), "{path}");
        let p = place.lock().unwrap();
        assert_eq!(st.fp, gate::models::fingerprint(&serialize(&p.dom, p.at(path))).unwrap(), "{path}");
    }
    // the same files again: nothing read, nothing planned
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((v["modelReads"].as_u64(), v["ops"].as_u64()), (Some(0), Some(0)), "{v}");
}

#[test]
fn a_changed_model_replaces_whole_and_an_edited_one_waits_for_force() {
    let home = temp_home("models-change");
    let (repo, r, place, _s, _pa) = models_copy(&home, &[("Shelf.rbxm", shelf_rbxm([200, 0, 0]))]);
    let shelf = "ReplicatedStorage.TS.Shelf";
    let board = "ReplicatedStorage.TS.Shelf.Board";
    assert_eq!(cli(&r, &repo, &["push"]).0, 0);
    let old = place.lock().unwrap().at(shelf);
    // the file changed, nobody edited it: replaced whole
    let green = shelf_rbxm([0, 200, 0]);
    std::fs::write(repo.join("out/Shelf.rbxm"), &green).unwrap();
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["modelReads"], 1, "{v}");
    let new = place.lock().unwrap().at(shelf);
    assert_ne!(old, new);
    assert!(place.lock().unwrap().dom.get_by_ref(old).is_none(), "the old root is gone");
    assert_eq!(gate_model(&place, shelf).blob, gate::deliver::hash_bytes(&green));
    assert_eq!(color_of(&place, board), rgb([0, 200, 0]));
    // a person edits it in the copy, and the file changes too: refused, nothing written
    place.lock().unwrap().set(board, "Color", rgb([1, 2, 3]));
    std::fs::write(repo.join("out/Shelf.rbxm"), shelf_rbxm([0, 0, 200])).unwrap();
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["refused"][0]["path"], shelf, "{v}");
    assert!(v["refused"][0]["reason"].as_str().unwrap().starts_with("edited in Studio and changed in the project"), "{v}");
    assert_eq!(color_of(&place, board), rgb([1, 2, 3]));
    // --force replaces it with the file
    let (code, v, _) = cli(&r, &repo, &["push", "--force"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(color_of(&place, board), rgb([0, 0, 200]));
}

#[test]
fn a_dropped_model_goes_unless_edited() {
    let home = temp_home("models-drop");
    let (repo, r, place, _s, _pa) = models_copy(&home, &[("Props/Shelf.rbxm", shelf_rbxm([200, 0, 0]))]);
    assert_eq!(cli(&r, &repo, &["push"]).0, 0);
    assert!(exists(&place, "ReplicatedStorage.TS.Props.Shelf"));
    // dropped, unedited: it goes, and its now-empty gate folder with it
    std::fs::remove_dir_all(repo.join("out/Props")).unwrap();
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 0, "{v}");
    assert!(!exists(&place, "ReplicatedStorage.TS.Props.Shelf") && !exists(&place, "ReplicatedStorage.TS.Props"), "{v}");
    // back, edited, dropped again: left in place, and its folder too
    std::fs::create_dir_all(repo.join("out/Props")).unwrap();
    std::fs::write(repo.join("out/Props/Shelf.rbxm"), shelf_rbxm([200, 0, 0])).unwrap();
    assert_eq!(cli(&r, &repo, &["push"]).0, 0);
    place.lock().unwrap().set("ReplicatedStorage.TS.Props.Shelf.Board", "Color", rgb([1, 2, 3]));
    std::fs::remove_dir_all(repo.join("out/Props")).unwrap();
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 0, "a removal left in place isn't a refusal: {v}");
    let kept: Vec<&str> = v["kept"].as_array().unwrap().iter().filter_map(|k| k["path"].as_str()).collect();
    assert!(kept.contains(&"ReplicatedStorage.TS.Props.Shelf"), "{v}");
    assert!(v["kept"].as_array().unwrap().iter().any(|k| k["reason"].as_str().unwrap().contains("edited in Studio; left in place")), "{v}");
    assert!(exists(&place, "ReplicatedStorage.TS.Props.Shelf") && exists(&place, "ReplicatedStorage.TS.Props"));
}

/// D29: a model replace or `modelDel` while a script inside it is open in an editor comes back as
/// a `failed` entry with the plugin's words, changes nothing, and the same push goes in once the
/// script is closed.
#[test]
fn a_model_with_an_open_script_is_neither_replaced_nor_deleted_until_closed() {
    let home = temp_home("models-open");
    let (repo, r, place, _s, _pa) = models_copy(&home, &[("Props/Shelf.rbxm", shelf_rbxm([200, 0, 0]))]);
    let shelf = "ReplicatedStorage.TS.Props.Shelf";
    let board = "ReplicatedStorage.TS.Props.Shelf.Board";
    let spin = "ReplicatedStorage.TS.Props.Shelf.Spin";
    let words = format!("{spin} is open in an editor in Studio; close it there, then push again");
    let failed_on = |v: &Value, path: &str| v["failed"].as_array().into_iter().flatten().find(|f| f["path"] == path).map(|f| f["reason"].as_str().unwrap_or("").to_string());
    assert_eq!(cli(&r, &repo, &["push"]).0, 0);
    // replace: the file changed while Spin is open -> failed, nothing changed
    let old = place.lock().unwrap().at(shelf);
    let stamp = gate_model(&place, shelf);
    place.lock().unwrap().open.insert(spin.into());
    let green = shelf_rbxm([0, 200, 0]);
    std::fs::write(repo.join("out/Props/Shelf.rbxm"), &green).unwrap();
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(failed_on(&v, shelf).as_deref(), Some(words.as_str()), "{v}");
    assert_eq!(place.lock().unwrap().at(shelf), old, "the old root stays");
    assert_eq!(color_of(&place, board), rgb([200, 0, 0]));
    assert_eq!(gate_model(&place, shelf), stamp, "the stamp stays");
    // closed: the same push replaces it
    place.lock().unwrap().open.clear();
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 0, "{v}");
    assert_ne!(place.lock().unwrap().at(shelf), old);
    assert_eq!(color_of(&place, board), rgb([0, 200, 0]));
    assert_eq!(gate_model(&place, shelf).blob, gate::deliver::hash_bytes(&green));
    // modelDel: the file dropped while Spin is open -> failed, the model and its folder stay
    place.lock().unwrap().open.insert(spin.into());
    std::fs::remove_dir_all(repo.join("out/Props")).unwrap();
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(failed_on(&v, shelf).as_deref(), Some(words.as_str()), "{v}");
    assert!(exists(&place, shelf) && exists(&place, "ReplicatedStorage.TS.Props"), "{v}");
    // closed: the next push deletes it and its folder
    place.lock().unwrap().open.clear();
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 0, "{v}");
    assert!(!exists(&place, shelf) && !exists(&place, "ReplicatedStorage.TS.Props"), "{v}");
}

#[test]
fn a_land_refuses_whole_on_an_edited_model_before_anything_is_written() {
    let home = temp_home("models-land");
    let (repo, project) = models_repo(&home, &[("Shelf.rbxm", shelf_rbxm([200, 0, 0]))]);
    let r = start(&home, &project);
    let attrs: Attrs = Arc::new(Mutex::new(BTreeMap::new()));
    let shared = Arc::new(Mutex::new(Place::reporting()));
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "pc1"), shared.clone(), attrs.clone());
    let (code, v, err) = land(&r, &repo, "pc1", &["--init"]);
    assert_eq!(code, 0, "{v} {err}");
    let source = |p: &Mutex<Place>| {
        let at = p_at(p, "ReplicatedStorage.TS.A");
        match p.lock().unwrap().dom.get_by_ref(at).unwrap().properties.get(&ustr("Source")) {
            Some(Variant::String(s)) => s.clone(),
            _ => String::new(),
        }
    };
    assert_eq!(source(&shared), "return 'a'\n");
    let landed = record(&attrs)["sha"].clone();
    // a person edits the model in the shared place; main changes it and the script
    shared.lock().unwrap().set("ReplicatedStorage.TS.Shelf.Board", "Color", rgb([1, 2, 3]));
    std::fs::write(repo.join("out/Shelf.rbxm"), shelf_rbxm([0, 200, 0])).unwrap();
    std::fs::write(repo.join("out/A.luau"), "return 'b'\n").unwrap();
    git(&repo, &["commit", "-qam", "change both"]);
    // refused whole: nothing written, the record unmoved
    let (code, v, _) = land(&r, &repo, "pc1", &[]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["wholeRefused"], true, "{v}");
    assert_eq!(v["refused"][0]["path"], "ReplicatedStorage.TS.Shelf", "{v}");
    assert_eq!(source(&shared), "return 'a'\n");
    assert_eq!(record(&attrs)["sha"], landed);
    // a dry run says so
    let (code, v, _) = land(&r, &repo, "pc1", &["--dry-run"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["wholeRefused"], true, "{v}");
    assert!(v["refused"].as_array().unwrap().iter().any(|x| x["path"] == "ReplicatedStorage.TS.Shelf"), "{v}");
    assert_eq!(v["modelReads"], 1, "{v}");
    // --partial lands the script and leaves the model
    let (_, v, _) = land(&r, &repo, "pc1", &["--partial"]);
    assert_eq!(source(&shared), "return 'b'\n", "{v}");
    assert_eq!(color_of(&shared, "ReplicatedStorage.TS.Shelf.Board"), rgb([1, 2, 3]));
}

#[test]
fn localization_tables_deliver_from_csv_and_keep_studio_edits() {
    let home = temp_home("tables");
    let csv = "Key,Source,es\nhi,Hello,Hola\n";
    let (repo, r, place, s, _pa) = models_copy(&home, &[("Loc.csv", csv.as_bytes().to_vec())]);
    let loc = "ReplicatedStorage.TS.Loc";
    let entries = |p: &Mutex<Place>| {
        let p = p.lock().unwrap();
        p.entries.get(&p.at(loc)).cloned().unwrap_or(Value::Null)
    };
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 0, "{v}");
    let at = p_at(&place, loc);
    assert_eq!(place.lock().unwrap().dom.get_by_ref(at).unwrap().class, "LocalizationTable");
    assert_eq!(entries(&place), json!([{"Key": "hi", "Source": "Hello", "Context": "", "Example": "", "Values": {"es": "Hola"}}]));
    let raw = attr_str(&place.lock().unwrap().dom, at, "GateTable").unwrap();
    assert_eq!(gate::models::parse_stamp(&raw).unwrap().blob, gate::deliver::hash(csv));
    assert_eq!(cli(&r, &repo, &["push"]).1["ops"], 0);
    // the csv changes: delivered
    std::fs::write(repo.join("out/Loc.csv"), "Key,Source,es\nhi,Hello,Buenas\n").unwrap();
    assert_eq!(cli(&r, &repo, &["push"]).0, 0);
    assert_eq!(entries(&place)[0]["Values"]["es"], "Buenas");
    // an entry edited in Studio, and the csv changes too: refused; --force sets the csv's
    {
        let mut p = place.lock().unwrap();
        let t = p.at(loc);
        p.entries.insert(t, json!([{"Key": "hi", "Source": "Hello", "Context": "", "Example": "", "Values": {"es": "Mine"}}]));
    }
    post_report(&r.base, &s, &place);
    std::fs::write(repo.join("out/Loc.csv"), "Key,Source,es\nhi,Hello,Ole\n").unwrap();
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["refused"][0]["reason"], "entries edited in Studio and changed in the project (gate push --force sets the csv's)", "{v}");
    assert_eq!(entries(&place)[0]["Values"]["es"], "Mine");
    assert_eq!(cli(&r, &repo, &["push", "--force"]).0, 0);
    assert_eq!(entries(&place)[0]["Values"]["es"], "Ole");
    // dropped and unedited: gone by rmdir
    std::fs::remove_file(repo.join("out/Loc.csv")).unwrap();
    let (code, v, _) = cli(&r, &repo, &["push"]);
    assert_eq!(code, 0, "{v}");
    assert!(!exists(&place, loc), "{v}");
}

#[test]
fn a_dry_run_reads_models_but_writes_nothing() {
    let home = temp_home("models-dry");
    let (repo, r, place, _s, _pa) = models_copy(&home, &[("Shelf.rbxm", shelf_rbxm([200, 0, 0])), ("Sign.rbxmx", sign_rbxmx())]);
    let (code, v, _) = cli(&r, &repo, &["push", "--dry-run"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["modelReads"], 2, "{v}");
    let models: Vec<&Value> = v["plan"].as_array().unwrap().iter().filter(|o| o["op"] == "model").collect();
    assert_eq!(models.len(), 2, "{v}");
    assert!(models.iter().any(|o| o["path"] == "ReplicatedStorage.TS.Shelf" && o["file"] == "out/Shelf.rbxm" && o["replace"] == false), "{v}");
    assert!(!exists(&place, "ReplicatedStorage.TS"), "a dry run wrote");
}

#[test]
fn a_land_of_models_warns_while_older_gates_can_land_here() {
    let home = temp_home("models-warn");
    let (repo, project) = models_repo(&home, &[("Loc.csv", b"Key,en\nhi,Hello\n".to_vec())]);
    let r = start(&home, &project);
    let attrs: Attrs = Arc::new(Mutex::new(BTreeMap::new()));
    let shared = Arc::new(Mutex::new(Place::reporting()));
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "pc1"), shared.clone(), attrs.clone());
    let warns = |v: &Value| v["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("(.rbxm, .rbxmx, .csv)"));
    let (code, v, err) = land(&r, &repo, "pc1", &["--init"]);
    assert_eq!(code, 0, "{v} {err}");
    assert!(warns(&v), "{v}");
    let (code, v, _) = land(&r, &repo, "pc1", &["--min-gate", "1.1.0"]);
    assert_eq!(code, 0, "{v}");
    assert!(!warns(&v), "{v}");
    assert_eq!(attrs.lock().unwrap().get("GateMinGate").map(String::as_str), Some("1.1.0"));
}

// ---------------------------------------------------------------------------------------------
// gate world merge: a git conflict on a unit file, resolved in the copy

type Edit = Box<dyn FnOnce(&mut Place)>;

/// The plinth committed as the merge base, then branch `theirs` (its copy edit pulled and
/// committed) and the starting branch with `ours` on top, then `git merge theirs`, which leaves
/// the unit in conflict. The copy holds ours, as pulled.
fn conflicted_plinth(name: &str, theirs: Edit, ours: Edit) -> (PathBuf, Running, Arc<Mutex<Place>>, Plugin) {
    let home = temp_home(name);
    let (wt, project) = worktree(&home, "wt");
    register(&Copies::new(&home.join(".gate")), "a", Some(&wt));
    let r = start(&home, &project);
    let place = Arc::new(Mutex::new(Place::new()));
    build_plinth(&mut place.lock().unwrap());
    let plugin = Plugin::run(&r.base, &connect(&r, "a", &["test", "world"]), place.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!(code, 0, "{v}");
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "base"]);
    git(&wt, &["checkout", "-q", "-b", "theirs"]);
    theirs(&mut place.lock().unwrap());
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "plinth"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    git(&wt, &["commit", "-qam", "theirs"]);
    git(&wt, &["checkout", "-q", "-"]);
    let (code, v, _) = cli(&r, &wt, &["world", "push", "plinth"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pushed")), "{v}");
    ours(&mut place.lock().unwrap());
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "plinth"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    git(&wt, &["commit", "-qam", "ours"]);
    let out = std::process::Command::new("git").args(["merge", "-q", "--no-edit", "theirs"]).current_dir(&wt).output().unwrap();
    assert!(!out.status.success(), "git merged the unit by itself: {}", String::from_utf8_lossy(&out.stdout));
    assert!(git(&wt, &["ls-files", "-u", "--", "world/units/plinth.rbxm"]).contains("plinth.rbxm"), "the unit isn't in conflict");
    (wt, r, place, plugin)
}

fn move_top(y: f32) -> Edit {
    Box::new(move |p: &mut Place| p.set("Workspace.Plinth.Top", "CFrame", Variant::CFrame(CFrame::new(Vector3::new(0.0, y, 0.0), Matrix3::identity()))))
}

fn colour_base(c: [u8; 3]) -> Edit {
    Box::new(move |p: &mut Place| p.set("Workspace.Plinth.Base", "Color", Variant::Color3uint8(Color3uint8::new(c[0], c[1], c[2]))))
}

fn unmerged(wt: &Path) -> bool {
    !git(wt, &["ls-files", "-u", "--", "world/units/plinth.rbxm"]).trim().is_empty()
}

#[test]
fn world_merge_two_branches_moving_different_parts_merge_without_a_person() {
    let (wt, r, place, _p) = conflicted_plinth("merge-both", move_top(3.5), colour_base([10, 20, 30]));
    // a dry run plans from git alone: theirs' move, nothing written
    let before = place.lock().unwrap().unit_bytes("plinth");
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth", "--dry-run"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("planned")), "{v}");
    assert!(v["ops"].to_string().contains(".CFrame") && !v["ops"].to_string().contains(".Color"), "{v}");
    assert_eq!(place.lock().unwrap().unit_bytes("plinth"), before);
    assert!(unmerged(&wt));
    // an unpulled edit in the copy: refused, nothing written (D1)
    place.lock().unwrap().set("Workspace.Plinth.Step", "Anchored", Variant::Bool(false));
    let edited = place.lock().unwrap().unit_bytes("plinth");
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("editedInCopy")), "{v}");
    assert!(v["changes"].to_string().contains("Anchored true -> false"), "{v}");
    assert_eq!(place.lock().unwrap().unit_bytes("plinth"), edited);
    assert!(unmerged(&wt));
    // dropped (the worktree holds ours during the merge): then the merge runs
    let (code, v, _) = cli(&r, &wt, &["world", "push", "plinth", "--force"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pushed")), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("merged")), "{v}");
    assert!(v["changes"].to_string().contains("Plinth.Top: CFrame moved 2 studs"), "{v}");
    assert!(v["staged"].to_string().contains("units/plinth.rbxm"), "{v}");
    // the copy, the worktree and the index hold Studio's bytes, both edits in them
    let merged = place.lock().unwrap().unit_bytes("plinth");
    assert_eq!(std::fs::read(wt.join("world/units/plinth.rbxm")).unwrap(), merged);
    assert_eq!(git_bytes(&wt, &["cat-file", "blob", ":world/units/plinth.rbxm"]), merged);
    assert!(!unmerged(&wt));
    let dump = gate::world::cli::textconv(&wt.join("world/units/plinth.rbxm")).unwrap();
    assert!(dump.contains("CFrame = pos (0, 3.5, 0) rot identity"), "{dump}");
    assert!(dump.contains("Color = RGB(10, 20, 30)"), "{dump}");
    // the next push plans nothing; the merge commits; a second merge has none to resolve
    let (code, v, _) = cli(&r, &wt, &["world", "push", "plinth", "--dry-run"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("unchanged")), "{v}");
    git(&wt, &["commit", "-q", "--no-edit"]);
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("no merge in progress"), "{v}");
}

#[test]
fn world_merge_same_property_clash_lists_both_values_and_writes_nothing() {
    let (wt, r, place, _p) = conflicted_plinth("merge-clash", colour_base([200, 0, 0]), colour_base([10, 20, 30]));
    let before = place.lock().unwrap().unit_bytes("plinth");
    let file = std::fs::read(wt.join("world/units/plinth.rbxm")).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    let c = &v["conflicts"].as_array().unwrap_or_else(|| panic!("no conflicts: {v}"))[0];
    let gid = gid_at(&place, "Workspace.Plinth.Base");
    assert_eq!((c["gid"].as_str(), c["prop"].as_str()), (Some(gid.as_str()), Some("Color")), "{v}");
    assert_eq!((c["base"].as_str(), c["ours"].as_str(), c["theirs"].as_str()), (Some("RGB(120, 120, 120)"), Some("RGB(10, 20, 30)"), Some("RGB(200, 0, 0)")), "{v}");
    assert_eq!(c["take"].as_str(), Some(format!("{gid}.Color").as_str()), "{v}");
    // nothing written: the copy, the worktree's file and the conflict stay
    assert_eq!(place.lock().unwrap().unit_bytes("plinth"), before);
    assert_eq!(std::fs::read(wt.join("world/units/plinth.rbxm")).unwrap(), file);
    assert!(unmerged(&wt));
    // a copy that holds another version (here the merge base, pushed and so gate's own): ours
    // goes in whole first, then --ours settles the clash as ours has it
    std::fs::write(wt.join("world/units/plinth.rbxm"), git_bytes(&wt, &["cat-file", "blob", ":1:world/units/plinth.rbxm"])).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "push", "plinth"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pushed")), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth", "--ours"]);
    assert_eq!((code, v["state"].as_str(), v["pushedOurs"].as_bool()), (0, Some("merged"), Some(true)), "{v}");
    assert_eq!(v["resolved"][0]["took"].as_str(), Some("ours"), "{v}");
    assert_eq!(prop_at(&place, "Workspace.Plinth.Base", "Color"), Some(Variant::Color3uint8(Color3uint8::new(10, 20, 30))));
    assert_eq!(git_bytes(&wt, &["cat-file", "blob", ":world/units/plinth.rbxm"]), git_bytes(&wt, &["cat-file", "blob", "HEAD:world/units/plinth.rbxm"]));
    assert!(!unmerged(&wt));
}

#[test]
fn world_merge_take_theirs_resolves_one_clash() {
    let theirs: Edit = Box::new(|p: &mut Place| {
        colour_base([200, 0, 0])(p);
        move_top(3.5)(p);
    });
    let (wt, r, place, _p) = conflicted_plinth("merge-take", theirs, colour_base([10, 20, 30]));
    let gid = gid_at(&place, "Workspace.Plinth.Base");
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth", "--take", &format!("{gid}.Color=theirs")]);
    assert_eq!((code, v["state"].as_str()), (0, Some("merged")), "{v}");
    assert!(v["conflicts"].is_null(), "{v}");
    assert_eq!(v["warnings"].as_array().map(Vec::len), Some(0), "{v}");
    assert_eq!((v["resolved"][0]["took"].as_str(), v["resolved"][0]["prop"].as_str()), (Some("theirs"), Some("Color")), "{v}");
    // theirs' colour (the one named) and theirs' move (no clash) both in
    assert_eq!(prop_at(&place, "Workspace.Plinth.Base", "Color"), Some(Variant::Color3uint8(Color3uint8::new(200, 0, 0))));
    let dump = gate::world::cli::textconv(&wt.join("world/units/plinth.rbxm")).unwrap();
    assert!(dump.contains("CFrame = pos (0, 3.5, 0) rot identity") && dump.contains("Color = RGB(200, 0, 0)"), "{dump}");
    assert_eq!(git_bytes(&wt, &["cat-file", "blob", ":world/units/plinth.rbxm"]), place.lock().unwrap().unit_bytes("plinth"));
    assert!(!unmerged(&wt));
}

#[test]
fn world_merge_exact_mode_keeps_sub_tolerance_edit() {
    // ours nudged Top 1e-4 studs (under Studio's settle tolerance), theirs moved it 2 studs: a
    // land's settled compare would overwrite the nudge; git's three files compare exactly
    let (wt, r, place, _p) = conflicted_plinth("merge-exact", move_top(3.5), move_top(1.5001));
    let gid = gid_at(&place, "Workspace.Plinth.Top");
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    let c = &v["conflicts"][0];
    assert_eq!((c["gid"].as_str(), c["prop"].as_str()), (Some(gid.as_str()), Some("CFrame")), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth", "--take", &format!("{gid}.CFrame=ours")]);
    assert_eq!((code, v["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(prop_at(&place, "Workspace.Plinth.Top", "CFrame"), Some(Variant::CFrame(CFrame::new(Vector3::new(0.0, 1.5001, 0.0), Matrix3::identity()))));
    assert!(!unmerged(&wt));
}

#[test]
fn world_merge_a_part_written_apply_puts_ours_back_so_the_rerun_merges() {
    let (wt, r, place, _p) = conflicted_plinth("merge-partial", move_top(3.5), colour_base([10, 20, 30]));
    let ours = place.lock().unwrap().unit_bytes("plinth");
    // theirs' ops are written, then the plugin's second half fails: no stamp for that write
    place.lock().unwrap().fail_finish = true;
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("notApplied")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate put ours back in copy"), "{v}");
    assert_eq!(place.lock().unwrap().unit_bytes("plinth"), ours, "ours is back in the copy");
    assert!(unmerged(&wt));
    // so the rerun finds the copy holding ours (not editedInCopy) and merges
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("merged")), "{v}");
    assert!(!unmerged(&wt));
}

#[test]
fn world_merge_stages_theirs_child_order() {
    // theirs put Base after Step and recoloured it; ours recoloured it too and --ours keeps
    // ours' colour, so theirs' reorder is all the merge changes
    let theirs: Edit = Box::new(|p: &mut Place| {
        colour_base([200, 0, 0])(p);
        let (b, m) = (p.at("Workspace.Plinth.Base"), p.at("Workspace.Plinth"));
        p.dom.transfer_within(b, m);
    });
    let (wt, r, place, _p) = conflicted_plinth("merge-order", theirs, colour_base([10, 20, 30]));
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth", "--ours"]);
    assert_eq!((code, v["state"].as_str()), (0, Some("merged")), "{v}");
    assert!(!v["warnings"].to_string().contains("in another order"), "{v}");
    {
        let p = place.lock().unwrap();
        let kids: Vec<String> = p.dom.get_by_ref(p.at("Workspace.Plinth")).unwrap().children().iter().map(|c| p.dom.get_by_ref(*c).unwrap().name.clone()).collect();
        assert_eq!(kids, ["Top", "Step", "Base"], "{v}");
    }
    let merged = place.lock().unwrap().unit_bytes("plinth");
    assert_eq!(std::fs::read(wt.join("world/units/plinth.rbxm")).unwrap(), merged);
    assert_eq!(git_bytes(&wt, &["cat-file", "blob", ":world/units/plinth.rbxm"]), merged);
    assert_ne!(merged, git_bytes(&wt, &["cat-file", "blob", "HEAD:world/units/plinth.rbxm"]), "theirs' order is staged");
    assert!(!unmerged(&wt));
}

/// The merge's pull checks scripts as `gate world pull` does: one theirs brought that the project
/// also delivers leaves the unit unstaged and named under `refused`. Terrain boxes aren't merged.
#[test]
fn world_merge_refuses_a_script_the_project_maps_and_terrain_boxes() {
    let theirs: Edit = Box::new(|p: &mut Place| {
        colour_base([200, 0, 0])(p);
        let model = p.at("Workspace.Plinth");
        let code = p.dom.insert(model, InstanceBuilder::new("Folder").with_name("Code"));
        p.dom.insert(code, InstanceBuilder::new("Script").with_name("Door").with_property("Source", "print('door')\n"));
    });
    let (wt, r, _place, _p) = conflicted_plinth("merge-mapped", theirs, move_top(3.5));
    let ours = git_bytes(&wt, &["cat-file", "blob", "HEAD:world/units/plinth.rbxm"]);
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "terrain:0_0_0"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("not terrain boxes"), "{v}");
    std::fs::create_dir_all(wt.join("plinthcode")).unwrap();
    std::fs::write(wt.join("plinthcode/Door.server.luau"), "print('door')\n").unwrap();
    let project = wt.join("default.project.json");
    let was = std::fs::read_to_string(&project).unwrap();
    std::fs::write(
        &project,
        r#"{"name":"t","servePlaceIds":[1],"gate":{"world":"world"},"tree":{"$className":"DataModel","ReplicatedStorage":{"$className":"ReplicatedStorage","TS":{"$path":"out"}},"Workspace":{"$className":"Workspace","Plinth":{"$className":"Model","Code":{"$path":"plinthcode"}}}}}"#,
    )
    .unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "merge", "plinth"]);
    assert_eq!((code, v["state"].as_str()), (1, Some("failed")), "{v}");
    assert_eq!((v["refused"][0]["path"].as_str(), v["refused"][0]["file"].as_str()), (Some("Workspace.Plinth.Code.Door"), Some("plinthcode/Door.server.luau")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("code the project also delivers"), "{v}");
    assert!(unmerged(&wt), "nothing is staged");
    assert_eq!(std::fs::read(wt.join("world/units/plinth.rbxm")).unwrap(), ours);
    // the mapping moved away: the pull takes the merged unit, as the error says
    std::fs::write(&project, was).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "plinth"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    let dump = gate::world::cli::textconv(&wt.join("world/units/plinth.rbxm")).unwrap();
    assert!(dump.contains("Color = RGB(200, 0, 0)") && dump.contains("CFrame = pos (0, 3.5, 0) rot identity") && dump.contains("Door"), "{dump}");
}

// ---------------------------------------------------------------------------------------------
// terrain boxes in copies (W7)

/// A grass floor 4 voxels deep across boxes 0_0_0 and 1_0_0, and a rock hill in 0_0_0.
fn sculpt(t: &mut FakeTerrain) {
    t.fill([0, 0, 0], [64, 4, 32], 2);
    t.fill([8, 4, 8], [12, 8, 12], 3);
}

/// A road in box 0_0_0 painted with slot 12 (Asphalt, variant Road), which the place has.
fn road(t: &mut FakeTerrain, len: i32) {
    t.variants.insert("Road".into());
    t.slots.insert(12, json!({"material": "Asphalt", "variant": "Road", "color": [0.1, 0.1, 0.1]}));
    t.fill([0, 3, 20], [len, 4, 22], 12);
}

fn tbox<'a>(v: &'a Value, id: &str) -> &'a Value {
    v["terrain"]["boxes"].as_array().and_then(|l| l.iter().find(|b| b["id"] == id)).unwrap_or_else(|| panic!("no terrain box {id} in {v}"))
}

/// A worktree with copy `a` (sculpted, plugin with `terrain`) and the boxes 0_0_0..1_0_0 added.
fn terrain_setup(name: &str, paint: impl FnOnce(&mut FakeTerrain)) -> (PathBuf, Running, Arc<Mutex<Place>>, Plugin) {
    let home = temp_home(name);
    let (wt, project) = worktree(&home, "wt");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&wt));
    register(&c, "b", None);
    register(&c, "c", None);
    let r = start(&home, &project);
    let place = Arc::new(Mutex::new(Place::new()));
    paint(&mut place.lock().unwrap().terrain);
    let p = Plugin::run(&r.base, &connect(&r, "a", &["test", "world", "terrain"]), place.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "add", "terrain:0_0_0..1_0_0"]);
    assert_eq!(code, 0, "{v}");
    (wt, r, place, p)
}

#[test]
fn terrain_add_declares_range() {
    let (wt, r, place, _p) = terrain_setup("t-add", sculpt);
    let dir = wt.join("world/terrain");
    let decl = std::fs::read_to_string(dir.join("terrain.json")).unwrap();
    assert!(decl.contains("\"0_0_0..1_0_0\""), "{decl}");
    for (id, corner) in [("0_0_0", [0, 0, 0]), ("1_0_0", [32, 0, 0])] {
        let vox = std::fs::read(dir.join(format!("{id}.vox"))).unwrap();
        assert_eq!(vox, place.lock().unwrap().terrain.read(corner), "{id}.vox isn't what the copy holds");
        assert!(std::fs::read(dir.join(format!("{id}.rbxm"))).unwrap().starts_with(b"<roblox!"), "{id}.rbxm");
    }
    // serve dropped the uploads once the CLI had them
    for job in 1..10 {
        let got = AGENT.get(&format!("{}/gate/world/blob?job={job}&unit=0_0_0.vox", r.base)).call();
        assert!(matches!(got, Err(ureq::Error::Status(404, _))), "job {job} still holds its .vox");
    }
    let slots = std::fs::read_to_string(dir.join("slots.json")).unwrap();
    assert!(slots.contains(r#""slot":2,"material":"Grass""#) && slots.contains(r#""slot":3,"material":"Rock""#), "{slots}");
    let ga = std::fs::read_to_string(wt.join(".gitattributes")).unwrap();
    assert!(ga.contains("world/terrain/*.vox -text diff=gate-world -merge") && ga.contains("world/**/*.rbxm -text diff=gate-world -merge"), "{ga}");
    // the same range again: declared already, pulled again (unchanged), and where it is in studs
    let (code, v, _) = cli(&r, &wt, &["world", "add", "terrain:1_0_0..0_0_0"]);
    assert_eq!(v["terrain"]["studs"], json!({"min": [0, 0, 0], "max": [256, 128, 128]}), "{v}");
    assert_eq!((code, v["terrain"]["declared"].as_bool(), tbox(&v, "0_0_0")["state"].as_str()), (0, Some(false), Some("unchanged")), "{v}");
    // an overlapping range, and Terrain as a unit: refused, nothing declared
    let (code, v, _) = cli(&r, &wt, &["world", "add", "terrain:1_0_0..2_0_0"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("overlaps the declared range terrain:0_0_0..1_0_0"), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Terrain"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate world add terrain:"), "{v}");
    assert_eq!(std::fs::read_to_string(dir.join("terrain.json")).unwrap(), decl);
    // status per box, slots too
    let (code, v, _) = cli(&r, &wt, &["world", "status"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str(), v["terrain"]["slots"]["state"].as_str()), (0, Some("clean"), Some("clean"), Some("clean")), "{v}");
    // a box nobody declared isn't pulled
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "terrain:4_0_0"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("isn't declared"), "{v}");
}

#[test]
fn terrain_pull_writes_only_changed_boxes() {
    let (wt, r, place, _p) = terrain_setup("t-pull", sculpt);
    let dir = wt.join("world/terrain");
    let before0 = std::fs::metadata(dir.join("0_0_0.vox")).unwrap().modified().unwrap();
    let rbxm0 = std::fs::read(dir.join("0_0_0.rbxm")).unwrap();
    // a tunnel through the floor of box 1_0_0
    place.lock().unwrap().terrain.fill([40, 0, 10], [44, 4, 14], 0);
    let (code, v, _) = cli(&r, &wt, &["world", "status", "terrain"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str()), (0, Some("clean"), Some("editedInCopy")), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str()), (Some("unchanged"), Some("pulled")), "{v}");
    let words = tbox(&v, "1_0_0")["changes"].to_string();
    assert!(words.contains("64 voxel(s) changed in studs (160, 0, 40) to (176, 16, 56)") && words.contains("slot 2 Grass: 4096 -> 4032 voxels"), "{words}");
    assert_eq!(std::fs::read(dir.join("1_0_0.vox")).unwrap(), place.lock().unwrap().terrain.read([32, 0, 0]));
    // the untouched box's files weren't written
    assert_eq!(std::fs::metadata(dir.join("0_0_0.vox")).unwrap().modified().unwrap(), before0);
    assert_eq!(std::fs::read(dir.join("0_0_0.rbxm")).unwrap(), rbxm0);
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "terrain:1_0_0"]);
    assert_eq!((code, tbox(&v, "1_0_0")["state"].as_str(), v["terrain"]["slots"]["state"].as_str()), (0, Some("unchanged"), Some("unchanged")), "{v}");

    // a pull with a box it can't read writes nothing and stamps nothing: the edits stay the
    // copy's, so a push of the files still refuses them
    let files = |id: &str| std::fs::read(dir.join(format!("{id}.vox"))).unwrap();
    let was = (files("0_0_0"), files("1_0_0"));
    {
        let mut p = place.lock().unwrap();
        p.terrain.fill([0, 4, 0], [2, 6, 2], 3);
        p.terrain.fill([60, 4, 0], [62, 6, 2], 3);
        p.garble.insert("1_0_0".into());
    }
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str()), (1, Some("notWritten"), Some("failed")), "{v}");
    assert_eq!((files("0_0_0"), files("1_0_0")), was);
    let (code, v, _) = cli(&r, &wt, &["world", "push"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str()), (2, Some("refused"), Some("refused")), "{v}");
}

#[test]
fn terrain_textconv_reads_in_words() {
    let (wt, r, place, _p) = terrain_setup("t-textconv", sculpt);
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "terrain"]);
    road(&mut place.lock().unwrap().terrain, 8);
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!(code, 0, "{v}");
    let diff = git(&wt, &["diff", "--", "world/terrain"]);
    // the slot table, the box's totals by material, and only the layer the road is in
    assert!(diff.contains(r#"+    {"slot":12,"material":"Asphalt","variant":"Road","color":[0.1,0.1,0.1]}"#), "{diff}");
    assert!(diff.contains("-  slot 2 Grass: 4096 voxels") && diff.contains("+  slot 2 Grass: 4080 voxels") && diff.contains("+  slot 12 Road (Asphalt): 16 voxels"), "{diff}");
    assert!(diff.contains("+layer y  3 (studs +12..+16): 1024 solid, 0 water [slot 2 Grass 1008, slot 12 Road (Asphalt) 16]"), "{diff}");
    assert!(!diff.contains("-layer y  0") && !diff.contains("1_0_0.vox"), "{diff}");
    git(&wt, &["commit", "-qam", "road"]);
    let shown = git(&wt, &["show", "HEAD", "--", "world/terrain/0_0_0.vox"]);
    assert!(shown.contains(" terrain box (.vox): 4160 solid voxels") && shown.contains("+  slot 12 Road (Asphalt): 16 voxels"), "textconv didn't run: {shown}");
}

#[test]
fn terrain_push_into_copy_reads_back_equal() {
    let (wt, r, place_a, _pa) = terrain_setup("t-push", sculpt);
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "terrain"]);
    let files: Vec<Vec<u8>> = ["0_0_0", "1_0_0"].iter().map(|id| std::fs::read(wt.join(format!("world/terrain/{id}.vox"))).unwrap()).collect();
    // copy b: a lone rock where the floor will be, nothing else
    let place_b = Arc::new(Mutex::new(Place::new()));
    place_b.lock().unwrap().terrain.fill([50, 10, 5], [52, 12, 7], 3);
    let _pb = Plugin::run(&r.base, &connect(&r, "b", &["world", "terrain"]), place_b.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b", "--dry-run"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str()), (0, Some("planned"), Some("planned")), "{v}");
    assert!(place_b.lock().unwrap().terrain.log.is_empty(), "a dry run wrote");
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!(code, 0, "{v}");
    for (k, (id, corner)) in [("0_0_0", [0, 0, 0]), ("1_0_0", [32, 0, 0])].into_iter().enumerate() {
        assert_eq!((tbox(&v, id)["state"].as_str(), tbox(&v, id)["exact"].as_bool()), (Some("pushed"), Some(true)), "{v}");
        assert_eq!(place_b.lock().unwrap().terrain.read(corner), files[k], "{id} doesn't read back as the file");
    }
    // pasteEmptyCells: the rock copy b had in the box is gone
    assert!(!place_b.lock().unwrap().terrain.voxels.contains_key(&[50, 10, 5]));
    // the next push and pull are no-ops
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str(), v["terrain"]["slots"]["state"].as_str()), (0, Some("unchanged"), Some("unchanged")), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "--copy", "b"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str()), (0, Some("unchanged"), Some("unchanged")), "{v}");
    assert!(git(&wt, &["status", "--porcelain"]).trim().is_empty(), "the pull changed files");
    // an edit made in copy b since the push: refused (exit 2) unless --force
    place_b.lock().unwrap().terrain.fill([0, 4, 0], [2, 6, 2], 3);
    let (code, v, _) = cli(&r, &wt, &["world", "status", "--copy", "b"]);
    assert_eq!(tbox(&v, "0_0_0")["state"].as_str(), Some("editedInCopy"), "{v}");
    git(&wt, &["checkout", "--", "."]);
    place_a.lock().unwrap().terrain.fill([0, 0, 0], [1, 1, 1], 0);
    let (code2, _, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!((code, code2), (0, 0));
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(tbox(&v, "0_0_0")["changes"].to_string().contains("slot 3 Rock: 64 -> 72 voxels"), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b", "--force"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str()), (0, Some("pushed")), "{v}");
    assert_eq!(place_b.lock().unwrap().terrain.read([0, 0, 0]), std::fs::read(wt.join("world/terrain/0_0_0.vox")).unwrap());
}

type SlotTo = Option<(&'static str, &'static str, f64)>;

/// Rewrites `slots.json`: each slot set to `(material, variant, grey)`, or dropped (`None`).
fn edit_slots(wt: &Path, edits: &[(u8, SlotTo)]) {
    use gate::world::terrain::{parse_slots, slots_text, Slot};
    let f = wt.join("world/terrain/slots.json");
    let mut list = parse_slots(&std::fs::read_to_string(&f).unwrap()).unwrap();
    for (n, to) in edits {
        list.retain(|s| s.slot != *n);
        if let Some((m, v, c)) = to {
            list.push(Slot { slot: *n, material: m.to_string(), variant: v.to_string(), color: [*c; 3] });
        }
    }
    std::fs::write(f, slots_text(&list)).unwrap();
}

fn slots_state(v: &Value) -> &str {
    v["terrain"]["slots"]["state"].as_str().unwrap_or_else(|| panic!("no slot state in {v}"))
}

/// slots.json is the whole place's: a pull of one box takes what the copy changed and keeps what
/// main added, refuses a slot both changed, and repairs a file that doesn't read. A push never
/// resets a slot a box still uses.
#[test]
fn terrain_pull_merges_the_slot_table() {
    let (wt, r, place, _p) = terrain_setup("t-merge", sculpt);
    let file = wt.join("world/terrain/slots.json");
    let text = || std::fs::read_to_string(&file).unwrap();
    // main added slot 12 (merged here, not pushed yet); the copy recoloured slot 2
    edit_slots(&wt, &[(12, Some(("Asphalt", "Road", 0.1)))]);
    place.lock().unwrap().terrain.slots.insert(2, json!({"material": "Grass", "variant": "", "color": [0.9, 0.9, 0.9]}));
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "terrain:1_0_0"]);
    assert_eq!((code, slots_state(&v)), (0, "pulled"), "{v}");
    assert!(text().contains(r#""slot":12,"material":"Asphalt""#) && text().contains(r#""slot":2,"material":"Grass","variant":"","color":[0.9,0.9,0.9]"#), "{}", text());
    assert!(v["terrain"]["slots"]["kept"][0].as_str().unwrap().contains("slot 12") && v["warnings"].to_string().contains("ahead of copy a for slot(s) 12"), "{v}");
    let was = text();
    let (code, v, _) = cli(&r, &wt, &["world", "add", "terrain:5_0_0"]);
    assert_eq!((code, text() == was), (0, true), "{v}");
    let (_, v, _) = cli(&r, &wt, &["world", "status", "terrain"]);
    assert_eq!(slots_state(&v), "ahead", "{v}");

    // both sides changed slot 3: nothing is written, not the box either
    edit_slots(&wt, &[(3, Some(("Slate", "", 0.5)))]);
    {
        let mut p = place.lock().unwrap();
        p.terrain.slots.insert(3, json!({"material": "Brick", "variant": "", "color": [0.5, 0.2, 0.1]}));
        p.terrain.fill([40, 4, 0], [42, 6, 2], 2);
    }
    let was = (text(), std::fs::read(wt.join("world/terrain/1_0_0.vox")).unwrap());
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "terrain"]);
    assert_eq!((code, slots_state(&v), tbox(&v, "1_0_0")["state"].as_str()), (2, "refused", Some("notWritten")), "{v}");
    assert!(v["terrain"]["slots"]["error"].as_str().unwrap().contains("both changed slot(s) 3"), "{v}");
    assert_eq!((text(), std::fs::read(wt.join("world/terrain/1_0_0.vox")).unwrap()), was);
    // the way out it names: the copy's value in the file
    let line = r#"{"slot":3,"material":"Brick","variant":"","color":[0.5,0.2,0.1]}"#;
    assert!(v["terrain"]["slots"]["error"].as_str().unwrap().contains(line), "{v}");
    let t = text();
    std::fs::write(&file, t.replace(t.lines().find(|l| l.contains("\"slot\":3,")).unwrap().trim().trim_end_matches(','), line)).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "terrain"]);
    assert_eq!((code, tbox(&v, "1_0_0")["state"].as_str()), (0, Some("pulled")), "{v}");

    // slots.json lost slot 3, which box 0_0_0 uses: neither reset nor pasted, --force or not
    edit_slots(&wt, &[(3, None), (12, None)]);
    place.lock().unwrap().terrain.log.clear();
    for args in [&["world", "push"][..], &["world", "push", "--force"]] {
        let (code, v, _) = cli(&r, &wt, args);
        assert_eq!((code, slots_state(&v), tbox(&v, "0_0_0")["state"].as_str()), (2, "refused", Some("refused")), "{v}");
        assert!(tbox(&v, "0_0_0")["error"].as_str().unwrap().contains("uses slot 3, which world/terrain/slots.json doesn't define"), "{v}");
    }
    assert!(place.lock().unwrap().terrain.log.is_empty(), "{:?}", place.lock().unwrap().terrain.log);

    // merge markers: status and push say what to do, and the pull they name works
    std::fs::write(&file, format!("<<<<<<< HEAD\n{}=======\n>>>>>>> main\n", text())).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "status", "terrain"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate world pull terrain"), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "terrain"]);
    assert_eq!((code, slots_state(&v)), (0, "pulled"), "{v}");
    assert!(v["warnings"].to_string().contains("rewrote it from copy a's slot table"), "{v}");
    let (_, v, _) = cli(&r, &wt, &["world", "status", "terrain"]);
    assert_eq!(slots_state(&v), "clean", "{v}");
}

/// The slots a push set are stamped though another one failed: they don't read as the copy's
/// edits, and the repo's next change of one goes in without --force.
#[test]
fn terrain_failed_slot_leaves_the_others_stamped() {
    let (wt, r, _a, _pa) = terrain_setup("t-slotfail", sculpt);
    let place_b = Arc::new(Mutex::new(Place::new()));
    let _pb = Plugin::run(&r.base, &connect(&r, "b", &["world", "terrain"]), place_b.clone());
    let push = || cli(&r, &wt, &["world", "push", "--copy", "b"]);
    let (code, v, _) = push();
    assert_eq!(code, 0, "{v}");
    edit_slots(&wt, &[(3, Some(("Rock", "", 0.7))), (12, Some(("Asphalt", "Road", 0.1)))]);
    let (code, v, _) = push();
    assert_eq!((code, slots_state(&v)), (2, "notApplied"), "{v}");
    assert!(v["terrain"]["slots"]["error"].as_str().unwrap().contains("slot 12"), "{v}");
    let (_, v, _) = cli(&r, &wt, &["world", "status", "--copy", "b"]);
    assert_eq!(slots_state(&v), "ahead", "{v}");
    edit_slots(&wt, &[(3, Some(("Rock", "", 0.8)))]);
    place_b.lock().unwrap().terrain.variants.insert("Road".into());
    let (code, v, _) = push();
    assert_eq!((code, slots_state(&v)), (0, "pushed"), "{v}");
    assert_eq!(place_b.lock().unwrap().terrain.slots[&3]["color"], json!([0.8, 0.8, 0.8]));
}

/// D9 (a): a slot only the copy has isn't the repo's to reset, on no push; one the repo dropped is.
#[test]
fn terrain_push_leaves_slots_only_the_copy_has() {
    let (wt, r, _a, _pa) = terrain_setup("t-foreign", sculpt);
    let place_b = Arc::new(Mutex::new(Place::new()));
    place_b.lock().unwrap().terrain.slots.insert(40, json!({"material": "Brick", "variant": "", "color": [0.5, 0.2, 0.1]}));
    let _pb = Plugin::run(&r.base, &connect(&r, "b", &["world", "terrain"]), place_b.clone());
    edit_slots(&wt, &[(9, Some(("Sand", "", 0.9)))]);
    for args in [&["world", "push", "--copy", "b"][..], &["world", "push", "--copy", "b"], &["world", "push", "--copy", "b", "--force"]] {
        let (code, v, _) = cli(&r, &wt, args);
        assert_eq!(code, 0, "{v}");
        assert!(v["terrain"]["slots"]["kept"][0].as_str().unwrap().contains("slot 40"), "{v}");
    }
    let (_, v, _) = cli(&r, &wt, &["world", "status", "--copy", "b"]);
    assert_eq!(slots_state(&v), "copyOnly", "{v}");
    edit_slots(&wt, &[(9, None)]);
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, slots_state(&v)), (0, "pushed"), "{v}");
    assert_eq!(place_b.lock().unwrap().terrain.log, ["slot 9", "paste 0_0_0", "paste 1_0_0", "reset 9"]);
    assert!(place_b.lock().unwrap().terrain.slots.contains_key(&40));
}

/// Units and terrain in one command: a terrain half that fails leaves the units' report; the
/// word `terrain` is never a new unit's id; a bad terrain.json stops no unit.
#[test]
fn terrain_error_keeps_the_units_report() {
    let (wt, r, place_a, _pa) = terrain_setup("t-both", |_| {});
    build_plinth(&mut place_a.lock().unwrap());
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!(code, 0, "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!((code, state_of(&v, "plinth").as_str(), tbox(&v, "0_0_0")["state"].as_str()), (0, "unchanged", Some("unchanged")), "{v}");
    let place_b = Arc::new(Mutex::new(Place::new()));
    let _pb = Plugin::run(&r.base, &connect(&r, "b", &["world"]), place_b.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, v["exitCode"].as_i64(), state_of(&v, "plinth").as_str()), (1, Some(1), "pushed"), "{v}");
    assert!(v["terrain"]["error"].as_str().unwrap().contains("gate plugin install"), "{v}");
    for cmd in ["pull", "status"] {
        let (code, v, _) = cli(&r, &wt, &["world", cmd, "--copy", "b"]);
        assert_eq!((code, v["units"].as_array().map(Vec::len)), (1, Some(1)), "{v}");
        assert!(v["terrain"]["error"].is_string(), "{v}");
    }
    for args in [&["world", "add", "Workspace.Map.Terrain"][..], &["world", "add", "Workspace.Plinth", "--id", "terrain"]] {
        let (code, v, _) = cli(&r, &wt, args);
        assert_eq!(code, 2, "{v}");
        assert!(v["error"].as_str().unwrap().contains("--id"), "{v}");
    }
    let decl = wt.join("world/terrain/terrain.json");
    std::fs::write(&decl, "<<<<<<< HEAD\n").unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "push", "plinth"]);
    assert_eq!((code, state_of(&v, "plinth").as_str()), (0, "unchanged"), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "push", "terrain"]);
    assert_eq!(code, 1, "{v}");
    // a unit an older gate let be called `terrain` keeps the word
    let units_file = wt.join("world/units.json");
    let t = std::fs::read_to_string(&units_file).unwrap();
    std::fs::write(&units_file, t.replace(r#""id":"plinth""#, r#""id":"terrain""#)).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "status", "terrain"]);
    assert_eq!((code, units(&v)[0]["id"].as_str(), v["terrain"].is_null()), (0, Some("terrain"), true), "{v}");
    assert!(v["warnings"][0].as_str().unwrap().contains("terrain:<range>"), "{v}");
}

/// More boxes than one job carries: every job's boxes are written, stamped and pushed, the
/// slots only once; a box without its files is `missing`, the others still go.
#[test]
fn terrain_more_boxes_than_one_job() {
    let (wt, r, place, _p) = terrain_setup("t-many", sculpt);
    place.lock().unwrap().terrain.fill([35 * 32, 0, 0], [35 * 32 + 2, 2, 2], 3);
    let (code, v, _) = cli(&r, &wt, &["world", "add", "terrain:2_0_0..35_0_0"]);
    assert_eq!((code, v["terrain"]["boxes"].as_array().map(Vec::len), v["warnings"].as_array().map(Vec::len)), (0, Some(34), Some(0)), "{v}");
    // 36 boxes are declared now. The last is in the second job: its stamp tells the edit apart
    place.lock().unwrap().terrain.fill([35 * 32, 4, 0], [35 * 32 + 1, 5, 1], 3);
    let (_, v, _) = cli(&r, &wt, &["world", "status"]);
    assert_eq!((tbox(&v, "34_0_0")["state"].as_str(), tbox(&v, "35_0_0")["state"].as_str()), (Some("clean"), Some("editedInCopy")), "{v}");
    std::fs::remove_file(wt.join("world/terrain/34_0_0.rbxm")).unwrap();
    let place_b = Arc::new(Mutex::new(Place::new()));
    {
        // every box of copy b holds something, so every box is pasted; slot 3 differs
        let mut p = place_b.lock().unwrap();
        for x in 0..36 {
            p.terrain.fill([x * 32 + 9, 9, 9], [x * 32 + 10, 10, 10], 2);
        }
        p.terrain.slots.remove(&3);
    }
    let _pb = Plugin::run(&r.base, &connect(&r, "b", &["world", "terrain"]), place_b.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, tbox(&v, "34_0_0")["state"].as_str()), (2, Some("missing")), "{v}");
    let pushed = v["terrain"]["boxes"].as_array().unwrap().iter().filter(|b| b["state"] == "pushed" && b["exact"] == true).count();
    assert_eq!(pushed, 35, "{v}");
    let log = place_b.lock().unwrap().terrain.log.clone();
    assert_eq!((log.len(), log[0].as_str(), log.iter().filter(|l| l.starts_with("slot")).count()), (36, "slot 3", 1), "{log:?}");
    assert_eq!(place_b.lock().unwrap().terrain.read([35 * 32, 0, 0]), std::fs::read(wt.join("world/terrain/35_0_0.vox")).unwrap());
}

/// A `.rbxm` that doesn't hold its `.vox`'s voxels (a merge that took each from another side):
/// the push's read-back says `drift`, and a pull from a copy that holds the `.vox` repairs it.
/// A box or slot changed while a pull runs isn't stamped, with a warning.
#[test]
fn terrain_mismatched_region_drifts_until_a_pull_repairs_it() {
    let (wt, r, place, _p) = terrain_setup("t-drift", sculpt);
    let dir = wt.join("world/terrain");
    let good = std::fs::read(dir.join("0_0_0.rbxm")).unwrap();
    std::fs::copy(dir.join("1_0_0.rbxm"), dir.join("0_0_0.rbxm")).unwrap();
    let place_b = Arc::new(Mutex::new(Place::new()));
    let _pb = Plugin::run(&r.base, &connect(&r, "b", &["world", "terrain"]), place_b.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    let b = tbox(&v, "0_0_0");
    assert_eq!((code, b["state"].as_str(), b["exact"].as_bool(), tbox(&v, "1_0_0")["state"].as_str()), (2, Some("drift"), Some(false), Some("pushed")), "{v}");
    assert!(b["changes"].to_string().contains("slot 3 Rock: 64 -> 0 voxels"), "{v}");
    let vox = std::fs::read(dir.join("0_0_0.vox")).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "terrain"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str()), (0, Some("pulled"), Some("unchanged")), "{v}");
    assert!(tbox(&v, "0_0_0")["changes"].to_string().contains("didn't match the .vox"), "{v}");
    assert_eq!((std::fs::read(dir.join("0_0_0.rbxm")).unwrap(), std::fs::read(dir.join("0_0_0.vox")).unwrap()), (good, vox));
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str()), (0, Some("pushed")), "{v}");

    // a person sculpts and changes a slot between the pull's read and its stamps
    place.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| {
        p.terrain.fill([40, 4, 0], [42, 6, 2], 2);
        p.terrain.slots.remove(&2);
    }));
    place.lock().unwrap().terrain.fill([50, 4, 0], [52, 6, 2], 2);
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!(code, 0, "{v}");
    let w = v["warnings"].to_string();
    assert!(w.contains("terrain box(es) 1_0_0 changed in copy a during the pull") && w.contains("the material slots changed in copy a during the pull"), "{v}");
    let (_, v, _) = cli(&r, &wt, &["world", "status"]);
    assert_eq!((tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str(), slots_state(&v)), (Some("clean"), Some("editedInCopy"), "editedInCopy"), "{v}");
}

/// W7-slots, copy side (D9 (a): gate sets the slots the repo changed, each a compare-and-swap):
/// a slot added in copy A is set in copy B before any box is pasted; a slot copy B changed since
/// its last push refuses the boxes that use it until --force.
#[test]
fn terrain_slot_added_in_copy_is_set_before_boxes() {
    let (wt, r, place_a, _pa) = terrain_setup("t-slots", |t| {
        sculpt(t);
        road(t, 8);
    });
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "road"]);
    let place_b = Arc::new(Mutex::new(Place::new()));
    place_b.lock().unwrap().terrain.variants.insert("Road".into());
    let _pb = Plugin::run(&r.base, &connect(&r, "b", &["world", "terrain"]), place_b.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, v["terrain"]["slots"]["state"].as_str()), (0, Some("pushed")), "{v}");
    assert!(v["terrain"]["slots"]["plan"].to_string().contains("set slot 12: empty -> Road (Asphalt) RGB(26, 26, 26)"), "{v}");
    assert_eq!(place_b.lock().unwrap().terrain.log, ["slot 12", "paste 0_0_0", "paste 1_0_0"], "slots go before boxes");
    assert_eq!(place_b.lock().unwrap().terrain.slots.get(&12), place_a.lock().unwrap().terrain.slots.get(&12));
    assert_eq!(place_b.lock().unwrap().terrain.read([0, 0, 0]), std::fs::read(wt.join("world/terrain/0_0_0.vox")).unwrap());
    // copy b repurposes slot 12 by hand; the road gets longer in copy a and is pulled
    place_b.lock().unwrap().terrain.slots.insert(12, json!({"material": "Brick", "variant": "", "color": [0.5, 0.2, 0.1]}));
    road(&mut place_a.lock().unwrap().terrain, 12);
    let (code, _, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!(code, 0);
    place_b.lock().unwrap().terrain.log.clear();
    let (code, v, _) = cli(&r, &wt, &["world", "status", "--copy", "b"]);
    assert_eq!((code, v["terrain"]["slots"]["state"].as_str(), tbox(&v, "0_0_0")["state"].as_str()), (0, Some("editedInCopy"), Some("ahead")), "{v}");
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b"]);
    assert_eq!((code, v["terrain"]["slots"]["state"].as_str(), tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str()), (2, Some("refused"), Some("refused"), Some("unchanged")), "{v}");
    assert!(tbox(&v, "0_0_0")["error"].as_str().unwrap().contains("uses slot 12"), "{v}");
    assert!(place_b.lock().unwrap().terrain.log.is_empty(), "a refused push wrote: {:?}", place_b.lock().unwrap().terrain.log);
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "b", "--force"]);
    assert_eq!((code, v["terrain"]["slots"]["state"].as_str(), tbox(&v, "0_0_0")["state"].as_str()), (0, Some("pushed"), Some("pushed")), "{v}");
    assert_eq!(place_b.lock().unwrap().terrain.log, ["slot 12", "paste 0_0_0"]);
    // a variant copy c lacks: the slot isn't set, and no box that uses it is pasted
    let place_c = Arc::new(Mutex::new(Place::new()));
    let _pc = Plugin::run(&r.base, &connect(&r, "c", &["world", "terrain"]), place_c.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "push", "--copy", "c"]);
    assert_eq!((code, v["terrain"]["slots"]["state"].as_str(), tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str()), (2, Some("notApplied"), Some("notApplied"), Some("pushed")), "{v}");
    assert_eq!(place_c.lock().unwrap().terrain.log, ["paste 1_0_0"]);
}

#[test]
fn terrain_jobs_go_only_into_copies_with_the_terrain_feature() {
    let home = temp_home("t-refuse");
    let (_wt, project) = worktree(&home, "wt");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", None);
    let r = start(&home, &project);
    let _s = connect(&r, "a", &["world"]);
    let t = json!({"boxes": [{"id": "0_0_0", "corner": [0, 0, 0]}], "slots": true});
    let (code, v) = post(&r.base, "/gate/world", json!({"copy": "a", "kind": "read", "units": [], "terrain": t}));
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("can't read or write terrain boxes"), "{v}");
    // the shared place: only with a plugin that lands terrain, and a write only under a lease
    let attrs: Attrs = Arc::default();
    let shared = |kind: &str, t: &Value| post(&r.base, "/gate/world", json!({"place": 1, "shared": true, "kind": kind, "units": [], "terrain": t}));
    connect_place_with(&r, &attrs, "PC-A", &["world", "worldLand", "terrain"]);
    let (code, v) = shared("read", &t);
    assert_eq!(code, 409, "{v}");
    assert!(v["error"].as_str().unwrap().contains("can't land terrain boxes"), "{v}");
    connect_place(&r, &attrs, "PC-A");
    for kind in ["apply", "adopt"] {
        let (code, v) = shared(kind, &t);
        assert_eq!(code, 400, "{v}");
        assert!(v["error"].as_str().unwrap().contains("names the land lease"), "{v}");
    }
    let lease = json!({"name": "GateLandLease_x", "landId": "1"});
    let (code, v) = shared("apply", &json!({"boxes": [], "lease": lease, "slotsStamp": []}));
    assert_eq!(code, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("live in the landed record"), "{v}");
    let (code, v) = shared("pull", &t);
    assert_eq!(code, 400, "{v}");
    let (code, v) = post(&r.base, "/gate/world", json!({"copy": "a", "kind": "read", "units": [{"id": "x", "path": "Workspace.X"}], "terrain": t}));
    assert_eq!(code, 400, "{v}");
    assert!(v["error"].as_str().unwrap().contains("lists no units"), "{v}");
}

// ---------------------------------------------------------------------------------------------
// terrain landed into the shared place (W7-land)

/// A repo whose main declares the boxes 0_0_0..1_0_0 as `paint` made them in copy `a`, and the
/// shared place (empty terrain) with a plugin that lands terrain.
struct TerrainLand {
    /// First, so they stop before the serve they poll.
    _plugins: Vec<Plugin>,
    repo: PathBuf,
    r: Running,
    copy: Arc<Mutex<Place>>,
    shared: Arc<Mutex<Place>>,
    attrs: Attrs,
}

fn terrain_main(name: &str, paint: impl FnOnce(&mut FakeTerrain)) -> TerrainLand {
    let home = temp_home(name);
    let (repo, project) = land_repo(&home, "repo");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let r = start(&home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    paint(&mut copy.lock().unwrap().terrain);
    let pa = Plugin::run(&r.base, &connect(&r, "a", &["test", "world", "terrain"]), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", "terrain:0_0_0..1_0_0"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "terrain"]);
    let shared = Arc::new(Mutex::new(Place::new()));
    let attrs: Attrs = Arc::default();
    let ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    TerrainLand { _plugins: vec![pa, ps], repo, r, copy, shared, attrs }
}

impl TerrainLand {
    /// `terrain_main`, landed once.
    fn landed(name: &str, paint: impl FnOnce(&mut FakeTerrain)) -> TerrainLand {
        let w = terrain_main(name, paint);
        let (code, v, _) = w.land(&["--init"]);
        assert_eq!(code, 0, "{v}");
        w
    }

    fn land(&self, args: &[&str]) -> (i32, Value, String) {
        land(&self.r, &self.repo, "PC-A", args)
    }

    /// Paints in the copy, pulls and commits.
    fn change(&self, what: &str, paint: impl FnOnce(&mut FakeTerrain)) {
        paint(&mut self.copy.lock().unwrap().terrain);
        let (code, v, _) = cli(&self.r, &self.repo, &["world", "pull", "terrain"]);
        assert_eq!(code, 0, "{v}");
        git(&self.repo, &["commit", "-qam", what]);
    }

    fn paint_live(&self, paint: impl FnOnce(&mut FakeTerrain)) {
        paint(&mut self.shared.lock().unwrap().terrain);
    }

    fn live(&self, corner: [i32; 3]) -> Vec<u8> {
        self.shared.lock().unwrap().terrain.read(corner)
    }

    /// What was written into the shared place since the last call.
    fn wrote(&self) -> Vec<String> {
        std::mem::take(&mut self.shared.lock().unwrap().terrain.log)
    }

    fn file(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.repo.join("world/terrain").join(name)).unwrap()
    }

    fn code(&self, text: &str) {
        std::fs::write(self.repo.join("out/A.luau"), text).unwrap();
        git(&self.repo, &["commit", "-qam", "code"]);
    }

    fn head(&self, what: &str) -> String {
        git(&self.repo, &["rev-parse", what]).trim().to_string()
    }
}

/// A land's report of one terrain box.
fn lbox<'a>(v: &'a Value, id: &str) -> &'a Value {
    tbox(&v["world"], id)
}

fn lstate(v: &Value, id: &str) -> String {
    lbox(v, id)["state"].as_str().unwrap().to_string()
}

fn lerror<'a>(v: &'a Value, id: &str) -> &'a str {
    lbox(v, id)["error"].as_str().unwrap_or_else(|| panic!("{id} has no error: {v}"))
}

fn tstamp(attrs: &Attrs, id: &str) -> Value {
    record(attrs)["world"]["terrain"]["boxes"][id].clone()
}

/// A tunnel through the floor of box 0_0_0: 64 voxels, studs (80, 0, 40) to (96, 16, 56).
fn tunnel(t: &mut FakeTerrain) {
    t.fill([20, 0, 10], [24, 4, 14], 0);
}

/// Someone's rock in box 0_0_0: 8 voxels, studs (0, 64, 0) to (8, 72, 8).
fn rock(t: &mut FakeTerrain) {
    t.fill([0, 16, 0], [2, 18, 2], 3);
}

#[test]
fn terrain_box_lands_carved_tunnel() {
    let w = terrain_main("tl-tunnel", sculpt);
    // the plan first: nothing written, no record
    let (code, v, _) = w.land(&["--init", "--dry-run"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (0, "planned", "planned"), "{v}");
    assert!(w.wrote().is_empty() && w.attrs.lock().unwrap().is_empty(), "a dry run wrote");
    // an empty live box no land stamped takes main's
    let (code, v, text) = w.land(&["--init"]);
    assert_eq!((code, v["state"].as_str(), lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (0, Some("done"), "landed", "landed"), "{v}\n{text}");
    assert_eq!((w.live([0, 0, 0]), w.live([32, 0, 0])), (w.file("0_0_0.vox"), w.file("1_0_0.vox")));
    assert_eq!(w.wrote(), ["paste 0_0_0", "paste 1_0_0"]);
    // the stamp: main's blobs, the commit, the read-back
    let s = tstamp(&w.attrs, "0_0_0");
    assert_eq!(s["sha"], w.head("main"));
    assert_eq!((s["vox"].as_str().unwrap(), s["rbxm"].as_str().unwrap()), (&*w.head("main:world/terrain/0_0_0.vox"), &*w.head("main:world/terrain/0_0_0.rbxm")));
    assert_eq!(s["live"], gate::world::terrain::fp(&w.file("0_0_0.vox")));
    assert!(w.shared.lock().unwrap().stamps.is_empty(), "nothing is stamped in the place itself");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");

    // a tunnel carved in the copy lands in its one box, code and all
    w.change("tunnel", tunnel);
    let (code, v, _) = w.land(&["--dry-run"]);
    assert_eq!((code, &v["world"]["terrain"]["pending"]), (0, &json!(["0_0_0"])), "{v}");
    assert!(lbox(&v, "0_0_0")["changes"].to_string().contains("64 voxel(s) changed in studs (80, 0, 40) to (96, 16, 56)"), "{v}");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (0, "landed"), "{v}");
    assert_eq!(w.wrote(), ["paste 0_0_0"]);
    assert_eq!(w.live([0, 0, 0]), w.file("0_0_0.vox"));
    assert_eq!((tstamp(&w.attrs, "0_0_0")["sha"].as_str(), tstamp(&w.attrs, "1_0_0")["sha"].as_str()), (Some(&*w.head("main")), Some(&*w.head("main~1"))));
    // --again pushes the code again and leaves the terrain alone
    let (code, v, _) = w.land(&["--again"]);
    assert_eq!((code, &v["world"]["terrain"]["pending"]), (0, &json!([])), "{v}");
    assert!(w.wrote().is_empty());
}

/// With a plugin that can't merge voxels (before W8), a box painted live refuses whole.
#[test]
fn terrain_box_painted_live_refuses_with_bounds() {
    let w = TerrainLand::landed("tl-painted", sculpt);
    let was = record(&w.attrs);
    w.wrote();
    w.shared.lock().unwrap().no_terrain_merge = true;
    w.paint_live(rock);
    // painted live alone is nobody's business: main's box didn't change
    w.code("return 'b'\n");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, &v["world"]["terrain"]["pending"]), (0, &json!([])), "{v}");
    w.change("tunnel", tunnel);
    let held = w.live([0, 0, 0]);
    for args in [&["--dry-run"][..], &[]] {
        let (code, v, text) = w.land(args);
        assert_eq!((code, lstate(&v, "0_0_0").as_str()), (2, "refused"), "{v}");
        let b = lbox(&v, "0_0_0");
        assert_eq!((b["changedVoxels"].as_u64(), &b["bounds"]), (Some(8), &json!({"min": [0, 64, 0], "max": [8, 72, 8]})), "{v}");
        assert!(lerror(&v, "0_0_0").contains("8 voxel(s), in studs (0, 64, 0) to (8, 72, 8)") && lerror(&v, "0_0_0").contains("--replace terrain:0_0_0"), "{v}");
        assert!(lerror(&v, "0_0_0").contains("can't merge voxels") && lerror(&v, "0_0_0").contains("gate plugin install"), "{v}");
        assert!(v["error"].as_str().unwrap().contains("1 terrain box(es)") || !args.is_empty(), "{v} {text}");
    }
    assert_eq!(w.live([0, 0, 0]), held);
    assert!(w.wrote().is_empty());
    assert_eq!(tstamp(&w.attrs, "0_0_0"), was["world"]["terrain"]["boxes"]["0_0_0"]);
}

#[test]
fn terrain_replace_overrides_live_paint() {
    let w = TerrainLand::landed("tl-replace", sculpt);
    w.wrote();
    w.paint_live(rock);
    w.paint_live(|t| t.fill([40, 8, 0], [41, 9, 1], 3));
    // names that aren't main's boxes
    for (arg, why) in [("terrain:5_0_0", "doesn't declare terrain box 5_0_0"), ("terrain:x", "--replace terrain:x")] {
        let (code, v, _) = w.land(&["--replace", arg]);
        assert_eq!(code, 1, "{v}");
        assert!(v["error"].as_str().unwrap().contains(why), "{v}");
    }
    let (code, v, _) = w.land(&["--take-ours", "terrain:0_0_0/x.y"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("give terrain:<box>") && v["error"].as_str().unwrap().contains("--replace terrain:<box>"), "{v}");
    // a bare --replace means units: the person's terrain stays
    let (code, v, _) = w.land(&["--replace"]);
    assert_eq!((code, &v["world"]["terrain"]["pending"]), (0, &json!([])), "{v}");
    // the one named box, though main's file didn't change; the other keeps its paint
    let (code, v, _) = w.land(&["--replace", "terrain:0_0_0"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["overEdits"].as_bool()), (0, "landed", Some(true)), "{v}");
    assert_eq!(v["codeAlreadyLanded"], true, "{v}");
    assert_eq!(w.wrote(), ["paste 0_0_0"]);
    assert_eq!(w.live([0, 0, 0]), w.file("0_0_0.vox"));
    assert_ne!(w.live([32, 0, 0]), w.file("1_0_0.vox"));
    // `terrain` is every box; the one already main's is just stamped
    let (code, v, _) = w.land(&["--replace", "terrain"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (0, "alreadyThere", "landed"), "{v}");
    assert_eq!(w.wrote(), ["paste 1_0_0"]);
}

#[test]
fn terrain_paint_between_read_and_write_aborts_box() {
    let w = TerrainLand::landed("tl-race", sculpt);
    w.change("tunnel and floor", |t| {
        tunnel(t);
        t.fill([40, 0, 10], [44, 4, 14], 0);
    });
    w.wrote();
    let stamp = tstamp(&w.attrs, "0_0_0");
    w.shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| rock(&mut p.terrain)));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (2, "notApplied", "landed"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("changed since gate read it"), "{v}");
    assert_eq!(w.wrote(), ["paste 1_0_0"]);
    assert!(w.shared.lock().unwrap().terrain.voxels.contains_key(&[0, 16, 0]), "the person's rock is gone");
    assert_eq!(tstamp(&w.attrs, "0_0_0"), stamp);
    // the next land sees the paint and keeps it beside main's tunnel (W8)
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["kept"].as_u64(), lbox(&v, "0_0_0")["written"].as_u64()), (0, "landed", Some(8), Some(64)), "{v}");
}

#[test]
fn terrain_readback_differs_is_contended() {
    let w = TerrainLand::landed("tl-contended", sculpt);
    w.change("tunnel", tunnel);
    let stamp = tstamp(&w.attrs, "0_0_0");
    w.shared.lock().unwrap().after_write.push(Box::new(|p: &mut Place| rock(&mut p.terrain)));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, v["state"].as_str(), lstate(&v, "0_0_0").as_str()), (2, Some("done"), "contended"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("8 voxel(s), in studs (0, 64, 0) to (8, 72, 8)"), "{v}");
    assert_eq!(tstamp(&w.attrs, "0_0_0"), stamp, "a contended box keeps its old stamp");
    assert_eq!(unsettled(&w)["boxes"]["0_0_0"]["vox"].as_str(), Some(&*w.head("main:world/terrain/0_0_0.vox")), "and stays marked, so it stays pending: {v}");
    // the code landed; the box is main's tunnel and the person's rock: a merge with nothing to
    // write (W8), stamped with what is there
    w.wrote();
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, v["codeAlreadyLanded"].as_bool(), lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["written"].as_u64()), (0, Some(true), "landed", Some(0)), "{v}");
    assert_eq!((w.wrote(), tstamp(&w.attrs, "0_0_0")["live"].as_str()), (vec![], Some(&*gate::world::terrain::fp(&w.live([0, 0, 0])))));
    let (code, v, _) = w.land(&["--replace", "terrain:0_0_0"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (0, "landed"), "{v}");
}

#[test]
fn terrain_refusal_refuses_code_unless_partial() {
    let w = TerrainLand::landed("tl-partial", sculpt);
    w.wrote();
    let was = record(&w.attrs);
    // rock painted live where main carves its tunnel: the same voxels, changed both ways
    w.paint_live(|t| t.fill([20, 0, 10], [24, 4, 14], 3));
    w.change("both boxes", |t| {
        tunnel(t);
        t.fill([40, 0, 10], [44, 4, 14], 0);
    });
    w.code("return 'partial'\n");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, v["state"].as_str(), v["applied"].as_u64()), (2, Some("refused"), None), "{v}");
    assert!(v["error"].as_str().unwrap().contains("nothing written (code included): 1 terrain box(es) refused (under world.terrain"), "{v}");
    assert!(w.wrote().is_empty());
    assert_eq!(record(&w.attrs), was);
    // --code-only leaves terrain and stamps alone
    let (code, v, _) = w.land(&["--code-only"]);
    assert_eq!((code, v["world"]["terrain"].is_null()), (0, true), "{v}");
    assert_eq!(record(&w.attrs)["world"], was["world"]);
    assert!(w.wrote().is_empty());
    w.code("return 'partial 2'\n");
    let (code, v, _) = w.land(&["--partial"]);
    assert_eq!((code, v["state"].as_str(), lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (2, Some("done"), "refused", "landed"), "{v}");
    assert_eq!(v["landed"], w.head("main"));
    assert_eq!(w.wrote(), ["paste 1_0_0"]);
    assert_eq!(tstamp(&w.attrs, "0_0_0"), was["world"]["terrain"]["boxes"]["0_0_0"]);
}

#[test]
fn terrain_stamp_survives_other_pc_code_land() {
    let w = TerrainLand::landed("tl-pc2", sculpt);
    let stamps = record(&w.attrs)["world"]["terrain"].clone();
    let home_b = temp_home("tl-pc2b");
    git(&home_b, &["clone", "-q", "-c", "core.autocrlf=false", "-b", "main", &w.repo.to_string_lossy(), "repo"]);
    let repo_b = gate::server::canonical(&home_b.join("repo")).unwrap();
    let rb = start(&home_b, &repo_b.join("default.project.json"));
    let _pb = Plugin::shared(&rb.base, &connect_place(&rb, &w.attrs, "PC-B"), w.shared.clone(), w.attrs.clone());
    w.code("return 'from b'\n");
    git(&repo_b, &["pull", "-q", "--ff-only"]);
    w.wrote();
    let (code, v, _) = land(&rb, &repo_b, "PC-B", &[]);
    assert_eq!((code, &v["world"]["terrain"]["pending"]), (0, &json!([])), "{v}");
    assert_eq!(record(&w.attrs)["by"]["machine"], "PC-B");
    assert_eq!(record(&w.attrs)["world"]["terrain"], stamps);
    // PC-B lands a box on top of PC-A's stamp: not a person's edit
    w.change("tunnel", tunnel);
    git(&repo_b, &["pull", "-q", "--ff-only"]);
    let (code, v, _) = land(&rb, &repo_b, "PC-B", &[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (0, "landed"), "{v}");
    assert_eq!(w.wrote(), ["paste 0_0_0"]);
}

#[test]
fn terrain_older_record_restamps_without_writing() {
    let w = TerrainLand::landed("tl-oldrec", sculpt);
    w.wrote();
    let edit = |f: &dyn Fn(&mut Value)| {
        let mut a = w.attrs.lock().unwrap();
        let k = a.keys().find(|k| k.starts_with("GateLanded_")).unwrap().clone();
        let mut rec: Value = serde_json::from_str(&a[&k]).unwrap();
        f(&mut rec);
        a.insert(k, rec.to_string());
    };
    let was = record(&w.attrs)["world"]["terrain"]["boxes"].clone();
    // a gate from before 1.4.0 landed and dropped the stamps: the boxes hold main's, so they are
    // stamped again, not pasted, and the land warns while such a gate may land there
    edit(&|r| {
        r.as_object_mut().unwrap().remove("world");
    });
    w.attrs.lock().unwrap().insert("GateMinGate".into(), "1.3.7".into());
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (0, "alreadyThere", "alreadyThere"), "{v}");
    assert!(v["warnings"].to_string().contains("--min-gate 1.4.0"), "{v}");
    assert!(w.wrote().is_empty());
    assert_eq!(record(&w.attrs)["world"]["terrain"]["boxes"], was);
    // fields a newer gate put beside the stamps stay; a stamp this gate can't read refuses
    edit(&|r| {
        r["world"]["terrain"]["later"] = json!({"x": 1});
        r["world"]["terrain"]["boxes"]["0_0_0"] = json!({"v": 2});
    });
    w.change("tunnel", tunnel);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (2, "refused"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("doesn't read"), "{v}");
    let (code, v, _) = w.land(&["--replace", "terrain:0_0_0"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (0, "landed"), "{v}");
    assert_eq!(record(&w.attrs)["world"]["terrain"]["later"], json!({"x": 1}));
}

#[test]
fn terrain_waits_for_a_plugin_that_lands_it() {
    let w = terrain_main("tl-oldplugin", sculpt);
    // the 1.5.0 plugin: terrain in copies only. Code lands, the terrain is refused with words
    let s = connect_place_with(&w.r, &w.attrs, "PC-A", &["test", "world", "worldLand", "regen", "terrain"]);
    let old = Plugin::shared(&w.r.base, &s, w.shared.clone(), w.attrs.clone());
    let (code, v, _) = w.land(&["--init"]);
    assert_eq!((code, v["state"].as_str(), lstate(&v, "0_0_0").as_str()), (2, Some("done"), "refused"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("can't land terrain boxes") && lerror(&v, "0_0_0").contains("gate plugin install"), "{v}");
    assert_eq!(v["landed"], w.head("main"));
    assert!(record(&w.attrs)["world"]["terrain"].is_null() && w.wrote().is_empty());
    // only the terrain waits now: nothing to land, the record stays as it is
    let rec = record(&w.attrs);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, v["codeAlreadyLanded"].as_bool()), (2, Some(true)), "{v}");
    assert!(v["error"].as_str().unwrap().contains("only terrain waits"), "{v}");
    assert_eq!(record(&w.attrs), rec);
    assert!(!w.attrs.lock().unwrap().keys().any(|k| k.starts_with("GateLandLease_")), "the lease is given back");
    let (code, v, _) = w.land(&["--dry-run"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (2, "refused"), "{v}");
    // the plugin updated
    drop(old);
    let _new = Plugin::shared(&w.r.base, &connect_place(&w.r, &w.attrs, "PC-A"), w.shared.clone(), w.attrs.clone());
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (0, "landed"), "{v}");
}

#[test]
fn terrain_job_never_reported_says_unknown() {
    let w = TerrainLand::landed("tl-lost", sculpt);
    w.change("tunnel", tunnel);
    let stamp = tstamp(&w.attrs, "0_0_0");
    {
        // the plugin pasted, then died before it reported
        let vox = gate::world::terrain::Vox::decode(&w.file("0_0_0.vox")).unwrap();
        let mut p = w.shared.lock().unwrap();
        p.lose_apply = true;
        p.before_apply.push(Box::new(move |p: &mut Place| p.terrain.paste([0, 0, 0], &vox)));
    }
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, v["state"].as_str(), lstate(&v, "0_0_0").as_str()), (1, Some("failed"), "unknown"), "{v}");
    assert!(v["error"].as_str().unwrap().contains("under world.terrain"), "{v}");
    assert_eq!(tstamp(&w.attrs, "0_0_0"), stamp);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (0, "alreadyThere"), "{v}");
}

fn slot_stamp(w: &TerrainLand) -> Value {
    record(&w.attrs)["world"]["terrain"]["slots"].clone()
}

fn lslots(v: &Value) -> &Value {
    &v["world"]["terrain"]["slots"]
}

#[test]
fn terrain_slot_lands_before_the_boxes_that_use_it() {
    let w = terrain_main("ts-set", |t| {
        sculpt(t);
        road(t, 8);
    });
    // the place lacks the variant: the slot isn't set, so the box that uses it isn't pasted
    let (code, v, _) = w.land(&["--init"]);
    assert_eq!((code, lslots(&v)["state"].as_str(), lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (2, Some("notApplied"), "notApplied", "landed"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("uses material slot 12, which wasn't set") && lerror(&v, "0_0_0").contains("was not found"), "{v}");
    assert!(v["error"].as_str().unwrap().contains("1 terrain box(es) and material slots didn't land cleanly"), "{v}");
    assert_eq!(slot_stamp(&w)["held"], json!({"12": null}), "the slot that failed keeps its base");
    assert_eq!(w.wrote(), ["paste 1_0_0"]);
    // it has the variant now: only what is left lands, the slot first
    w.paint_live(|t| {
        t.variants.insert("Road".into());
    });
    let (code, v, _) = w.land(&["--dry-run"]);
    assert_eq!((code, lslots(&v)["state"].as_str()), (0, Some("planned")), "{v}");
    assert!(lslots(&v)["plan"].to_string().contains("slot 12: empty -> Road (Asphalt) RGB(26, 26, 26)"), "{v}");
    let (code, v, text) = w.land(&[]);
    assert_eq!((code, lslots(&v)["state"].as_str(), lstate(&v, "0_0_0").as_str()), (0, Some("landed"), "landed"), "{v} {text}");
    assert_eq!(w.wrote(), ["slot 12", "paste 0_0_0"]);
    assert_eq!(slot_stamp(&w), json!({"blob": w.head("main:world/terrain/slots.json"), "sha": w.head("main")}));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
}

#[test]
fn terrain_live_repurposed_slot_refuses_boxes_using_it() {
    let w = TerrainLand::landed("ts-repurposed", sculpt);
    w.wrote();
    // someone made slot 3 (the hill's rock) mud, and changed slot 20, which main never had
    w.paint_live(|t| {
        t.slots.insert(3, json!({"material": "Mud", "variant": "", "color": [0.3, 0.2, 0.1]}));
        t.slots.insert(20, json!({"material": "Sand", "variant": "", "color": [0.9, 0.8, 0.5]}));
    });
    w.change("both boxes", |t| {
        tunnel(t);
        t.fill([40, 0, 10], [44, 4, 14], 0);
    });
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (2, "refused", "planned"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("uses material slot 3, which was repurposed in the shared place: Rock RGB(102, 102, 102) in main's slots.json, Mud"), "{v}");
    assert!(w.wrote().is_empty());
    let (code, v, _) = w.land(&["--partial"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (2, "refused", "landed"), "{v}");
    assert_eq!(w.shared.lock().unwrap().terrain.slots[&3]["material"], "Mud");
    // main's table over it, with the person's yes; slot 20 is nobody's of gate's
    let (code, v, _) = w.land(&["--replace", "terrain:slots"]);
    assert_eq!((code, lslots(&v)["state"].as_str(), lstate(&v, "0_0_0").as_str()), (0, Some("landed"), "landed"), "{v}");
    // another material goes in after the boxes
    assert_eq!(w.wrote(), ["paste 1_0_0", "paste 0_0_0", "slot 3"]);
    assert_eq!(w.shared.lock().unwrap().terrain.slots[&20]["material"], "Sand");
}

#[test]
fn terrain_live_colour_change_untouched_when_ours_unchanged() {
    let w = TerrainLand::landed("ts-colour", sculpt);
    w.wrote();
    w.paint_live(|t| {
        t.slots.insert(2, json!({"material": "Grass", "variant": "", "color": [0.0, 1.0, 0.0]}));
    });
    // a box that uses the slot, and another slot, land round it
    w.change("tunnel and slate", |t| {
        tunnel(t);
        t.slots.insert(30, json!({"material": "Slate", "variant": "", "color": [0.5, 0.5, 0.5]}));
    });
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lslots(&v)["state"].as_str(), lstate(&v, "0_0_0").as_str()), (0, Some("landed"), "landed"), "{v}");
    assert!(lslots(&v)["kept"].to_string().contains("slot 2: the place's Grass RGB(0, 255, 0) stays"), "{v}");
    assert_eq!(w.wrote(), ["slot 30", "paste 0_0_0"]);
    assert_eq!(w.shared.lock().unwrap().terrain.slots[&2]["color"], json!([0.0, 1.0, 0.0]));
}

#[test]
fn terrain_slot_changed_on_both_sides_refuses_the_land() {
    let w = TerrainLand::landed("ts-clash", sculpt);
    w.wrote();
    let grass = |c: [f64; 3]| json!({"material": "Grass", "variant": "", "color": c});
    w.paint_live(|t| {
        t.slots.insert(2, grass([0.0, 1.0, 0.0]));
    });
    w.change("greener, and slate", |t| {
        t.slots.insert(2, grass([0.0, 0.0, 1.0]));
        t.slots.insert(30, json!({"material": "Slate", "variant": "", "color": [0.5, 0.5, 0.5]}));
    });
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, v["state"].as_str(), &lslots(&v)["refused"]), (2, Some("refused"), &json!([2])), "{v}");
    assert!(v["error"].as_str().unwrap().contains("material slots refused (under world.terrain"), "{v}");
    assert!(lslots(&v)["error"].as_str().unwrap().contains("changed both in main"), "{v}");
    assert!(w.wrote().is_empty());
    // the rest with --partial: slot 2 keeps its base, so a later land still sees the clash, not
    // a change only main made
    let (code, v, _) = w.land(&["--partial"]);
    assert_eq!((code, lslots(&v)["state"].as_str()), (2, Some("refused")), "{v}");
    assert_eq!(w.wrote(), ["slot 30"]);
    assert_eq!(slot_stamp(&w)["held"]["2"]["color"], json!([0.2, 0.5, 0.1]), "{v}");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, &lslots(&v)["refused"]), (2, &json!([2])), "{v}");
    // the person takes theirs back: main's goes in
    w.paint_live(|t| {
        t.slots.insert(2, grass([0.2, 0.5, 0.1]));
    });
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lslots(&v)["state"].as_str()), (0, Some("landed")), "{v}");
    assert_eq!(w.wrote(), ["slot 2"]);
    assert!(slot_stamp(&w)["held"].is_null());
    // set, then changed while the land waited: contended, its base stays
    w.change("bluer", |t| {
        t.slots.insert(2, grass([0.0, 0.0, 0.5]));
    });
    w.shared.lock().unwrap().after_write.push(Box::new(move |p: &mut Place| {
        p.terrain.slots.insert(2, grass([1.0, 0.0, 0.0]));
    }));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lslots(&v)["state"].as_str()), (2, Some("contended")), "{v}");
    assert_eq!(slot_stamp(&w)["held"]["2"]["color"], json!([0.0, 0.0, 1.0]));
}

#[test]
fn terrain_slot_main_drops_is_emptied_last() {
    let w = TerrainLand::landed("ts-drop", |t| {
        sculpt(t);
        t.slots.insert(30, json!({"material": "Slate", "variant": "", "color": [0.5, 0.5, 0.5]}));
        t.fill([0, 8, 0], [1, 9, 1], 30);
    });
    w.wrote();
    // dropped while a box still uses it: the slot and the box that can't be pasted refuse
    let drop30 = |t: &mut FakeTerrain| {
        t.slots.remove(&30);
    };
    let slots = w.repo.join("world/terrain/slots.json");
    let was = std::fs::read_to_string(&slots).unwrap();
    let kept: Vec<&str> = was.lines().filter(|l| !l.contains("\"slot\":30")).collect();
    std::fs::write(&slots, kept.join("\n").replace("},\n  ]", "}\n  ]")).unwrap();
    git(&w.repo, &["commit", "-qam", "drop slot 30"]);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, &lslots(&v)["refused"]), (2, &json!([30])), "{v}");
    assert!(lslots(&v)["error"].as_str().unwrap().contains("terrain box 0_0_0 still uses it"), "{v}");
    assert!(w.wrote().is_empty());
    // the box repainted: it lands, then the slot goes, with a warning
    w.copy.lock().unwrap().terrain.fill([0, 8, 0], [1, 9, 1], 0);
    w.change("no slate", drop30);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lslots(&v)["state"].as_str(), lstate(&v, "0_0_0").as_str()), (0, Some("landed"), "landed"), "{v}");
    assert_eq!(w.wrote(), ["paste 0_0_0", "reset 30"]);
    assert!(v["warnings"].to_string().contains("material slot 30 (Slate"), "{v}");
}

#[test]
fn terrain_box_needs_mains_history_and_files() {
    let w = TerrainLand::landed("tl-history", sculpt);
    let stamp = tstamp(&w.attrs, "0_0_0");
    // landed from a branch main lacks (--force): its box isn't main's to undo
    git(&w.repo, &["checkout", "-q", "-b", "card"]);
    w.change("tunnel", tunnel);
    let (code, v, _) = w.land(&["--branch", "card"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (0, "landed"), "{v}");
    git(&w.repo, &["checkout", "-q", "main"]);
    w.code("return 'main'\n");
    let (code, v, _) = w.land(&["--force"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (2, "refused"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("main doesn't contain"), "{v}");
    git(&w.repo, &["merge", "-q", "--no-edit", "card"]);
    // a .rbxm from another commit than its .vox, and one that isn't there
    git(&w.repo, &["checkout", "-q", &format!("{}~1", w.head("card")), "--", "world/terrain/0_0_0.vox"]);
    git(&w.repo, &["rm", "-q", "world/terrain/1_0_0.rbxm"]);
    git(&w.repo, &["commit", "-qm", "half a revert"]);
    assert_eq!(w.head("main:world/terrain/0_0_0.vox"), stamp["vox"].as_str().unwrap());
    w.wrote();
    let was = w.live([0, 0, 0]);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (2, "notApplied"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("doesn't paste as its .vox"), "{v}");
    assert!(w.wrote().is_empty() && w.live([0, 0, 0]) == was);
    let (code, v, _) = w.land(&["--replace", "terrain:1_0_0", "--partial"]);
    assert_eq!((code, lstate(&v, "1_0_0").as_str()), (2, "refused"), "{v}");
    assert!(lerror(&v, "1_0_0").contains("doesn't have both"), "{v}");
}

#[test]
fn terrain_more_boxes_than_one_land_job() {
    let w = terrain_main("tl-many", sculpt);
    w.copy.lock().unwrap().terrain.fill([0, 0, 64], [40 * 32, 1, 65], 2);
    let (code, v, _) = cli(&w.r, &w.repo, &["world", "add", "terrain:0_0_2..39_0_2"]);
    assert_eq!(code, 0, "{v}");
    git(&w.repo, &["add", "-A"]);
    git(&w.repo, &["commit", "-qm", "many"]);
    let (code, v, _) = w.land(&["--init"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(record(&w.attrs)["world"]["terrain"]["boxes"].as_object().unwrap().len(), 42, "{v}");
    assert_eq!(w.live([39 * 32, 0, 64]), w.file("39_0_2.vox"));
    // undeclared: its stamp goes with the next land, the voxels stay
    std::fs::write(w.repo.join("world/terrain/terrain.json"), r#"{"ranges":["0_0_0..1_0_0"]}"#).unwrap();
    git(&w.repo, &["commit", "-qam", "drop the row"]);
    let (code, v, _) = w.land(&[]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(record(&w.attrs)["world"]["terrain"]["boxes"].as_object().unwrap().len(), 2, "{v}");
    assert_eq!(w.live([39 * 32, 0, 64]), w.file("39_0_2.vox"));
}

#[test]
fn terrain_unstamped_box_with_live_terrain_refuses() {
    let w = terrain_main("tl-unstamped", sculpt);
    w.paint_live(rock);
    let (code, v, _) = w.land(&["--init"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (2, "refused", "planned"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("no land of this repo put there") && lerror(&v, "0_0_0").contains("8 voxel(s), in studs (0, 64, 0) to (8, 72, 8)"), "{v}");
    assert!(w.wrote().is_empty() && w.attrs.lock().unwrap().is_empty());
    let (code, v, _) = w.land(&["--init", "--replace", "terrain:0_0_0"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["overEdits"].as_bool(), lstate(&v, "1_0_0").as_str()), (0, "landed", Some(true), "landed"), "{v}");
}

impl TerrainLand {
    fn adopt(&self, args: &[&str]) -> (i32, Value, String) {
        let mut a = vec!["world", "adopt"];
        a.extend(args);
        a.push("--shared");
        cli(&self.r, &self.repo, &a)
    }
}

#[test]
fn terrain_adopt_shared_commits_and_stamps() {
    let w = terrain_main("ta-adopt", sculpt);
    // a person sculpted box 0_0_0 live, with a slot of their own, and box 3_0_0 nobody declared
    w.paint_live(|t| {
        rock(t);
        t.slots.insert(40, json!({"material": "Mud", "variant": "", "color": [0.3, 0.2, 0.1]}));
        t.fill([5, 0, 5], [7, 1, 7], 40);
        t.fill([96, 0, 0], [98, 1, 2], 2);
    });
    // no landed record: nothing to stamp in
    let (code, v, _) = w.adopt(&["terrain:0_0_0"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("--code-only"), "{v}");
    let (code, v, _) = w.land(&["--init", "--code-only"]);
    assert_eq!(code, 0, "{v}");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (2, "refused"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("gate world adopt terrain:0_0_0 --shared"), "{v}");
    // a dirty world folder, a range half declared
    std::fs::write(w.repo.join("world/terrain/note.txt"), "x").unwrap();
    let (code, v, _) = w.adopt(&["terrain:0_0_0"]);
    assert_eq!(code, 1, "{v}");
    std::fs::remove_file(w.repo.join("world/terrain/note.txt")).unwrap();
    let (code, v, _) = w.adopt(&["terrain:1_0_0..3_0_0"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("both declared and undeclared"), "{v}");
    assert!(!w.attrs.lock().unwrap().keys().any(|k| k.starts_with("GateLandLease_")));

    // every declared box: 1_0_0 is empty there and main has a file, so a land brings it
    let before = w.head("HEAD");
    let (code, v, text) = w.adopt(&["terrain"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str(), tbox(&v, "1_0_0")["state"].as_str()), (0, Some("adopted"), Some("empty")), "{v} {text}");
    assert!(v["warnings"].to_string().contains("replaced this branch's, which never landed"), "{v}");
    let sha = w.head("HEAD");
    assert_eq!((v["commit"].as_str().unwrap(), w.head("HEAD~1")), (&*sha, before));
    assert!(git(&w.repo, &["log", "-1", "--format=%s"]).contains("world: adopt terrain from place 1"));
    assert!(git(&w.repo, &["status", "--porcelain"]).trim().is_empty());
    assert_eq!(w.file("0_0_0.vox"), w.live([0, 0, 0]));
    assert!(String::from_utf8(w.file("slots.json")).unwrap().contains(r#""slot":40,"material":"Mud""#));
    let s = tstamp(&w.attrs, "0_0_0");
    assert_eq!(s, json!({"vox": w.head("HEAD:world/terrain/0_0_0.vox"), "rbxm": w.head("HEAD:world/terrain/0_0_0.rbxm"), "sha": sha, "live": gate::world::terrain::fp(&w.live([0, 0, 0]))}));
    assert!(tstamp(&w.attrs, "1_0_0").is_null() && w.wrote().is_empty(), "an adopt writes nothing into the place");
    assert!(!w.attrs.lock().unwrap().keys().any(|k| k.starts_with("GateLandLease_")), "the lease is given back");

    // an undeclared range is declared and captured
    let (code, v, _) = w.adopt(&["terrain:3_0_0"]);
    assert_eq!((code, tbox(&v, "3_0_0")["state"].as_str()), (0, Some("adopted")), "{v}");
    assert!(String::from_utf8(w.file("terrain.json")).unwrap().contains("3_0_0"));

    // the land has only 1_0_0 left; then a change made in the copy on top of the adopted box
    // lands as a paste
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "1_0_0").as_str(), &v["world"]["terrain"]["pending"]), (0, "landed", &json!(["1_0_0"])), "{v}");
    let (code, v, _) = cli(&w.r, &w.repo, &["world", "push", "terrain", "--force"]);
    assert_eq!(code, 0, "{v}");
    w.wrote();
    w.change("tunnel", tunnel_floor);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (0, "landed"), "{v}");
    assert_eq!(w.wrote(), ["paste 0_0_0"]);
    assert!(w.shared.lock().unwrap().terrain.voxels.contains_key(&[0, 16, 0]), "the person's rock is still there");

    // adopting it again: nothing new there, no commit; once painted live it is
    let head = w.head("HEAD");
    let (code, v, _) = w.adopt(&["terrain:0_0_0"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str(), w.head("HEAD")), (2, Some("unchanged"), head), "{v}");
    assert!(!w.attrs.lock().unwrap().keys().any(|k| k.starts_with("GateLandLease_")), "the lease is given back");
    w.paint_live(|t| t.fill([10, 20, 10], [11, 21, 11], 3));
    let (code, v, _) = w.adopt(&["terrain:0_0_0"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str()), (0, Some("adopted")), "{v}");
    assert!(tbox(&v, "0_0_0")["changes"].to_string().contains("1 voxel(s) changed"), "{v}");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, &v["world"]["terrain"]["pending"]), (0, &json!([])), "{v}");
}

/// A dent in what is box 0_0_0's grass floor and nobody's rock.
fn tunnel_floor(t: &mut FakeTerrain) {
    t.fill([5, 0, 5], [7, 1, 7], 2);
}

#[test]
fn terrain_adopt_takes_the_slots_its_boxes_use() {
    let mud = || json!({"material": "Mud", "variant": "", "color": [0.3, 0.2, 0.1]});
    let w = TerrainLand::landed("ta-slots", |t| {
        sculpt(t);
        t.fill([40, 4, 8], [41, 5, 9], 3);
    });
    w.wrote();
    // slot 3 repurposed live, and box 0_0_0 painted: its base is known, so only the place changed
    // it and slots.json follows
    w.paint_live(|t| {
        rock(t);
        t.slots.insert(3, mud());
    });
    git(&w.repo, &["checkout", "-q", "-b", "card"]);
    let (code, v, _) = w.adopt(&["terrain:0_0_0"]);
    assert_eq!((code, v["terrain"]["slots"]["state"].as_str()), (0, Some("adopted")), "{v}");
    assert!(v["terrain"]["slots"]["changes"].to_string().contains("slot 3: Rock"), "{v}");
    assert_eq!(slot_stamp(&w), json!({"blob": w.head("card:world/terrain/slots.json"), "sha": w.head("card")}));
    // on a branch main lacks: main can't land over it, the stamp stays
    git(&w.repo, &["checkout", "-q", "main"]);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lslots(&v)["state"].as_str()), (2, "refused", Some("waits")), "{v}");
    assert!(lerror(&v, "0_0_0").contains("main doesn't contain"), "{v}");
    // nor can a branch without it adopt the box again over it
    w.paint_live(|t| t.fill([10, 20, 10], [11, 21, 11], 2));
    let (code, v, _) = w.adopt(&["terrain:0_0_0"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("which this branch doesn't contain"), "{v}");
    git(&w.repo, &["merge", "-q", "card"]);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, &v["world"]["terrain"]["pending"], v["world"]["terrain"]["slotsPending"].as_bool()), (0, &json!([]), Some(false)), "{v}");
    assert!(w.wrote().is_empty());
    // both sides changed a slot another box uses: refused, nothing written or committed
    let (code, v, _) = cli(&w.r, &w.repo, &["world", "push", "terrain", "--force"]);
    assert_eq!(code, 0, "{v}");
    w.change("slate", |t| {
        t.slots.insert(3, json!({"material": "Slate", "variant": "", "color": [0.5, 0.5, 0.5]}));
    });
    w.paint_live(|t| {
        t.slots.insert(3, json!({"material": "Sand", "variant": "", "color": [0.9, 0.8, 0.5]}));
    });
    let head = w.head("main");
    let (code, v, _) = w.adopt(&["terrain:0_0_0"]);
    assert_eq!((code, w.head("main")), (2, head), "{v}");
    assert!(v["error"].as_str().unwrap().contains("slot 3 is Slate") && v["error"].as_str().unwrap().contains("box 1_0_0 uses it"), "{v}");
    assert!(git(&w.repo, &["status", "--porcelain"]).trim().is_empty());
}

#[test]
fn terrain_adopt_under_held_lease_waits() {
    let w = TerrainLand::landed("ta-lease", sculpt);
    w.paint_live(rock);
    let name = {
        let a = w.attrs.lock().unwrap();
        a.keys().find(|k| k.starts_with("GateLanded_")).unwrap().replace("GateLanded_", "GateLandLease_")
    };
    let held = json!({"holder": "PC-B", "landId": "other", "until": 1_764_806_400.0 + 600.0}).to_string();
    w.attrs.lock().unwrap().insert(name.clone(), held.clone());
    let head = w.head("main");
    let (code, v, _) = w.adopt(&["terrain:0_0_0", "--wait", "0"]);
    assert_eq!((code, w.head("main")), (2, head.clone()), "{v}");
    assert!(v["error"].as_str().unwrap().contains("holds the lease") && v["error"].as_str().unwrap().contains("PC-B"), "{v}");
    assert_eq!(w.attrs.lock().unwrap()[&name], held, "another land's lease was touched");
    // it waits, and adopts once the land is done (the test lets go only when it says it waits):
    // nothing captured or committed before
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
        .args(["world", "adopt", "terrain:0_0_0", "--shared", "--json", "--port", &w.r.port.to_string()])
        .current_dir(&w.repo)
        .env("USERPROFILE", &w.r.home)
        .env("HOME", &w.r.home)
        .env("GATE_TIME_SCALE", scale().to_string())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = std::io::BufRead::lines(std::io::BufReader::new(child.stderr.take().unwrap()));
    // a child that ends without waiting closes its stderr, so this can't hang
    assert!(lines.by_ref().map_while(Result::ok).any(|l| l.contains("waiting: a land into place 1 holds the lease")), "it didn't wait");
    assert_eq!(w.head("main"), head);
    assert!(git(&w.repo, &["status", "--porcelain"]).trim().is_empty());
    w.attrs.lock().unwrap().remove(&name);
    let rest = std::thread::spawn(move || lines.map_while(Result::ok).collect::<Vec<_>>().join("\n"));
    let out = child.wait_with_output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((out.status.code(), tbox(&v, "0_0_0")["state"].as_str()), (Some(0), Some("adopted")), "{v} {}", rest.join().unwrap());
    assert_ne!(w.head("main"), head);
    assert_eq!(tstamp(&w.attrs, "0_0_0")["sha"], w.head("main"));
}

// ---------------------------------------------------------------------------------------------
// terrain an earlier land didn't settle, and paint that slot changes must not touch

fn slot_of(material: &str, color: [f64; 3]) -> Value {
    json!({"material": material, "variant": "", "color": color})
}

fn unsettled(w: &TerrainLand) -> Value {
    record(&w.attrs)["world"]["terrain"]["unsettled"].clone()
}

impl TerrainLand {
    /// Main's terrain files back to what they were at `sha`, committed.
    fn revert_to(&self, sha: &str) {
        git(&self.repo, &["checkout", "-q", sha, "--", "world/terrain"]);
        git(&self.repo, &["commit", "-qam", "revert"]);
    }

    fn live_slot(&self, n: u8) -> Value {
        self.shared.lock().unwrap().terrain.slot(n)
    }

    /// A land without --json: exit code, stdout, stderr.
    fn land_text(&self, args: &[&str]) -> (i32, String, String) {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_gate"))
            .arg("land")
            .args(args)
            .args(["--port", &self.r.port.to_string()])
            .current_dir(&self.repo)
            .env("USERPROFILE", &self.r.home)
            .env("HOME", &self.r.home)
            .env("GATE_TIME_SCALE", scale().to_string())
            .env("GATE_LAND_SETTLE_MS", "0")
            .env("GATE_LAND_REGEN_WAIT_MS", "0")
            .env("GATE_MACHINE", "PC-A")
            .output()
            .unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
    }
}

#[test]
fn terrain_write_nobody_reported_is_read_again() {
    let w = TerrainLand::landed("tu-lost", sculpt);
    let v1 = w.head("main");
    let (floor, stamp) = (w.live([0, 0, 0]), tstamp(&w.attrs, "0_0_0"));
    w.change("tunnel", tunnel);
    // the plugin pastes main's box, then dies before it reports
    let lose = || {
        let vox = gate::world::terrain::Vox::decode(&w.file("0_0_0.vox")).unwrap();
        let mut p = w.shared.lock().unwrap();
        p.lose_apply = true;
        p.before_apply.push(Box::new(move |p: &mut Place| p.terrain.paste([0, 0, 0], &vox)));
    };
    lose();
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (1, "unknown"), "{v}");
    assert_eq!(tstamp(&w.attrs, "0_0_0"), stamp);
    let mark = json!({"boxes": {"0_0_0": {"vox": w.head("main:world/terrain/0_0_0.vox"), "rbxm": w.head("main:world/terrain/0_0_0.rbxm"), "sha": w.head("main")}}});
    assert_eq!(unsettled(&w), mark);
    // a land that leaves terrain alone keeps the mark
    w.code("return 'code only'\n");
    let (code, v, _) = w.land(&["--code-only"]);
    assert_eq!((code, unsettled(&w)), (0, mark), "{v}");
    // main takes the box back to the stamped one: the tunnel is gate's own, so the floor returns
    w.revert_to(&v1);
    assert_eq!(w.head("main:world/terrain/0_0_0.vox"), stamp["vox"].as_str().unwrap());
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (0, "landed"), "{v}");
    assert!(w.live([0, 0, 0]) == floor && unsettled(&w).is_null(), "{v}");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");

    // written, and then the lease is gone, so the land can't even record what it did
    w.change("tunnel again", tunnel);
    let attrs = w.attrs.clone();
    let lease = attrs.lock().unwrap().keys().find(|k| k.starts_with("GateLanded_")).unwrap().replace("GateLanded_", "GateLandLease_");
    let name = lease.clone();
    w.shared.lock().unwrap().after_write.push(Box::new(move |_: &mut Place| {
        attrs.lock().unwrap().insert(name, json!({"holder": "PC-B", "landId": "other", "until": 1_764_806_400.0 + 600.0}).to_string());
    }));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (1, "landed"), "{v}");
    assert!(v["error"].as_str().unwrap().contains("couldn't record the land"), "{v}");
    w.attrs.lock().unwrap().remove(&lease);
    // a later version of the box goes over it: nobody painted there
    w.change("and a pit", |t| t.fill([2, 0, 2], [4, 4, 4], 0));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), &lbox(&v, "0_0_0")["overEdits"]), (0, "landed", &Value::Null), "{v}");
    assert!(unsettled(&w).is_null());

    // lost again, then someone paints on top: refused, counted from what gate pasted
    w.change("a wall", |t| t.fill([0, 4, 30], [32, 6, 31], 3));
    lose();
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (1, "unknown"), "{v}");
    w.paint_live(rock);
    w.wrote();
    // the wall gate pasted is gate's own, the rock the person's: kept, nothing to write (W8)
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["kept"].as_u64(), lbox(&v, "0_0_0")["written"].as_u64()), (0, "landed", Some(8), Some(0)), "{v}");
    assert!(unsettled(&w).is_null() && w.wrote().is_empty(), "{v}");

    // a merge that never reported, then main takes its change back: the voxels gate merged go
    // back too, and the person's rock stays
    let before = w.head("main");
    w.change("a pillar", |t| t.fill([30, 4, 28], [31, 8, 29], 3));
    {
        let mut p = w.shared.lock().unwrap();
        p.lose_apply = true;
        p.before_apply.push(Box::new(|p: &mut Place| p.terrain.fill([30, 4, 28], [31, 8, 29], 3)));
    }
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (1, "unknown"), "{v}");
    assert!(!unsettled(&w).is_null());
    w.revert_to(&before);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["written"].as_u64(), lbox(&v, "0_0_0")["kept"].as_u64()), (0, "landed", Some(4), Some(8)), "{v}");
    let p = w.shared.lock().unwrap();
    assert!(!p.terrain.voxels.contains_key(&[30, 5, 28]) && p.terrain.voxels.contains_key(&[0, 16, 0]), "the pillar went, the rock stayed");
    drop(p);
    assert!(unsettled(&w).is_null(), "{v}");

    // another merge nobody reported on: adopted, the box is settled and the mark goes
    w.change("a post", |t| t.fill([12, 4, 28], [12, 8, 28], 3));
    w.shared.lock().unwrap().lose_apply = true;
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (1, "unknown"), "{v}");
    assert!(!unsettled(&w).is_null());
    let (code, v, _) = w.adopt(&["terrain:0_0_0"]);
    assert_eq!(code, 0, "{v}");
    assert!(unsettled(&w).is_null(), "{v}");
    assert!(v["warnings"].to_string().contains("into main before the next land"), "{v}");
}

#[test]
fn terrain_failed_replace_stays_reported() {
    let w = TerrainLand::landed("tu-replace", sculpt);
    w.paint_live(rock);
    // main's box didn't change; the person paints again while the replace runs
    w.shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| p.terrain.fill([0, 20, 0], [1, 21, 1], 3)));
    let (code, v, _) = w.land(&["--replace", "terrain:0_0_0"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (2, "notApplied"), "{v}");
    // main's box didn't change: a merge keeps all 9 painted voxels and writes nothing (W8)
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["kept"].as_u64(), lbox(&v, "0_0_0")["written"].as_u64()), (0, "landed", Some(9), Some(0)), "{v}");
    let (code, v, _) = w.land(&["--replace", "terrain:0_0_0"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (0, "landed"), "{v}");
    // the same for a slot only the place changed
    w.paint_live(|t| drop(t.slots.insert(2, slot_of("Grass", [0.0, 1.0, 0.0]))));
    w.shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| drop(p.terrain.slots.insert(2, slot_of("Grass", [1.0, 0.0, 0.0])))));
    let (code, v, _) = w.land(&["--replace", "terrain:slots"]);
    assert_eq!((code, lslots(&v)["state"].as_str()), (2, Some("notApplied")), "{v}");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, &lslots(&v)["refused"]), (2, &json!([2])), "{v}");
    assert!(lslots(&v)["error"].as_str().unwrap().contains("didn't finish cleanly"), "{v}");
    let (code, v, _) = w.land(&["--replace", "terrain:slots"]);
    assert_eq!((code, lslots(&v)["state"].as_str(), w.live_slot(2)), (0, Some("landed"), slot_of("Grass", [0.2, 0.5, 0.1])), "{v}");
    assert!(unsettled(&w).is_null());

    // a slot set in a job that never reported, which main then takes back
    let v1 = w.head("main");
    w.change("blue", |t| drop(t.slots.insert(2, slot_of("Grass", [0.0, 0.0, 1.0]))));
    {
        let mut p = w.shared.lock().unwrap();
        p.lose_apply = true;
        p.before_apply.push(Box::new(|p: &mut Place| drop(p.terrain.slots.insert(2, slot_of("Grass", [0.0, 0.0, 1.0])))));
    }
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lslots(&v)["state"].as_str()), (1, Some("unknown")), "{v}");
    w.revert_to(&v1);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lslots(&v)["state"].as_str(), w.live_slot(2)), (0, Some("landed"), slot_of("Grass", [0.2, 0.5, 0.1])), "{v}");
    assert!(unsettled(&w).is_null() && slot_stamp(&w)["held"].is_null());
}

#[test]
fn terrain_dropped_slot_stays_under_live_paint() {
    let slate = || slot_of("Slate", [0.5, 0.5, 0.5]);
    let w = TerrainLand::landed("ts-droplive", |t| {
        sculpt(t);
        t.slots.insert(30, slate());
        t.slots.insert(31, slate());
    });
    w.wrote();
    // someone paints with slot 30 in a box main didn't change; main drops the slot
    w.paint_live(|t| t.fill([0, 16, 0], [2, 18, 2], 30));
    w.change("drop slot 30", |t| drop(t.slots.remove(&30)));
    for args in [&[][..], &["--partial"], &["--replace", "terrain:slots"], &["--partial", "--replace", "terrain:slots"]] {
        let (code, v, _) = w.land(args);
        assert_eq!((code, &lslots(&v)["refused"], w.live_slot(30)), (2, &json!([30]), slate()), "{args:?} {v}");
        assert!(lslots(&v)["error"].as_str().unwrap().contains("terrain box 0_0_0 in the shared place holds voxels painted with that slot"), "{v}");
    }
    assert!(w.wrote().is_empty());
    // main's box over the paint, with the person's yes: then the slot goes
    let (code, v, _) = w.land(&["--replace", "terrain:0_0_0"]);
    assert_eq!((code, w.live_slot(30), w.wrote()), (0, Value::Null, vec!["paste 0_0_0".to_string(), "reset 30".into()]), "{v}");
    // painted with the slot after the plan, in a box that isn't landing
    w.change("drop slot 31, tunnel", |t| {
        t.slots.remove(&31);
        tunnel(t);
    });
    w.shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| p.terrain.fill([40, 16, 0], [41, 17, 1], 31)));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lslots(&v)["state"].as_str(), w.live_slot(31)), (2, "landed", Some("notApplied"), slate()), "{v}");
    assert!(lslots(&v)["error"].as_str().unwrap().contains("painted with it in terrain box 1_0_0"), "{v}");
}

#[test]
fn terrain_repurposed_slot_waits_for_refused_paint() {
    let (ground, snow) = (|| slot_of("Ground", [1.0, 0.0, 0.0]), || slot_of("Snow", [1.0, 1.0, 1.0]));
    let w = TerrainLand::landed("ts-repurpose", |t| {
        sculpt(t);
        t.slots.insert(24, ground());
        t.fill([0, 8, 0], [1, 9, 1], 24);
    });
    w.wrote();
    // main gives slot 24 another material and paints box 0_0_0 with 25 instead; box 1_0_0 gets
    // some of the new look
    w.change("snow", |t| {
        t.slots.insert(24, snow());
        t.slots.insert(25, ground());
        t.fill([0, 8, 0], [1, 9, 1], 25);
        t.fill([40, 8, 0], [41, 9, 1], 24);
    });
    // a person's paint with slot 24 in box 0_0_0, and they dug out the voxel main repaints: the
    // box stays, and so does the slot's look
    w.paint_live(|t| {
        t.fill([0, 16, 0], [2, 18, 2], 24);
        t.fill([0, 8, 0], [1, 9, 1], 0);
    });
    let (code, v, _) = w.land(&["--partial"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str(), &lslots(&v)["refused"]), (2, "refused", "refused", &json!([24])), "{v}");
    assert_eq!((w.live_slot(24), w.wrote()), (ground(), vec!["slot 25".to_string()]), "{v}");
    // main's table with the person's yes: it goes in, and the land says what it changes
    let (code, v, _) = w.land(&["--dry-run", "--replace", "terrain:slots"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["warnings"].to_string().contains("voxels painted with it in terrain box 0_0_0"), "{v}");

    // the paint taken back, and painted again between the plan and the write: the box isn't
    // pasted, and the slot, set only after the boxes, keeps its look for that paint
    w.paint_live(|t| {
        t.fill([0, 16, 0], [2, 18, 2], 0);
        t.fill([0, 8, 0], [1, 9, 1], 24);
    });
    w.wrote();
    w.shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| p.terrain.fill([0, 16, 0], [2, 18, 2], 24)));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str(), w.live_slot(24)), (2, "notApplied", "landed", ground()), "{v}");
    assert_eq!((lslots(&v)["state"].as_str(), w.wrote()), (Some("notApplied"), vec!["paste 1_0_0".to_string()]), "{v}");
    assert!(lslots(&v)["error"].as_str().unwrap().contains("slot 24: not set: terrain box 0_0_0 holds voxels painted with it"), "{v}");
    // box 1_0_0 landed with main's voxels in slot 24, which keeps its old look meanwhile
    assert!(v["warnings"].to_string().contains("terrain: box 1_0_0 landed, but material slot 24: Ground RGB(255, 0, 0) -> Snow RGB(255, 255, 255) wasn't set"), "{v}");

    // main's box over the paint, with the person's yes: then the slot takes the new look
    let (code, v, _) = w.land(&["--replace", "terrain:0_0_0"]);
    assert_eq!((code, w.live_slot(24), w.wrote()), (0, snow(), vec!["paste 0_0_0".to_string(), "slot 24".into()]), "{v}");
    // paint in a box that isn't landing at all holds the slot too
    w.paint_live(|t| t.fill([0, 16, 0], [2, 18, 2], 25));
    w.change("25 is mud", |t| {
        t.slots.insert(25, slot_of("Mud", [0.3, 0.2, 0.1]));
    });
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, &lslots(&v)["refused"], w.live_slot(25)), (2, &json!([25]), ground()), "{v}");
}

/// A box main stops declaring keeps its voxels in the shared place: a slot that the same land
/// empties or gives another material still reads it, and its stamp stays until that settles.
#[test]
fn terrain_slot_change_reads_the_boxes_main_stops_declaring() {
    let (slate, snow) = (|| slot_of("Slate", [0.5, 0.5, 0.5]), || slot_of("Snow", [1.0, 1.0, 1.0]));
    let w = TerrainLand::landed("ts-undeclared", |t| {
        sculpt(t);
        t.slots.insert(30, slate());
        t.slots.insert(31, slate());
        t.fill([40, 8, 0], [41, 9, 1], 30);
        t.fill([42, 8, 0], [43, 9, 1], 31);
    });
    w.wrote();
    // main stops declaring box 1_0_0 and, in the same commit, drops slot 30 and gives 31 snow
    std::fs::write(w.repo.join("world/terrain/terrain.json"), r#"{"ranges":["0_0_0..0_0_0"]}"#).unwrap();
    w.change("undeclare 1_0_0, slots", |t| {
        t.slots.remove(&30);
        t.slots.insert(31, snow());
    });
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, &lslots(&v)["refused"], w.live_slot(30), w.live_slot(31)), (2, &json!([30, 31]), slate(), slate()), "{v}");
    assert!(lslots(&v)["error"].as_str().unwrap().contains("terrain box 1_0_0, which main no longer declares"), "{v}");
    assert!(w.wrote().is_empty());
    // the rest lands; the slots wait, and so does the box's stamp, so the next land reads it again
    let (code, v, _) = w.land(&["--partial"]);
    assert_eq!((code, w.live_slot(30), w.live_slot(31), w.wrote()), (2, slate(), slate(), vec![]), "{v}");
    assert!(tstamp(&w.attrs, "1_0_0").is_object(), "{v}");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, &lslots(&v)["refused"], w.wrote()), (2, &json!([30, 31]), vec![]), "{v}");
    // that paint gone live: 31 takes snow and 30 goes, each with a warning; the stamp goes too
    w.paint_live(|t| t.fill([40, 8, 0], [43, 9, 1], 2));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, w.live_slot(30), w.live_slot(31), w.wrote()), (0, Value::Null, snow(), vec!["slot 31".to_string(), "reset 30".into()]), "{v}");
    let warnings = v["warnings"].to_string();
    assert!(warnings.contains("material slot 31: Slate") && warnings.contains("takes the new look") && warnings.contains("gate doesn't look at terrain outside them"), "{v}");
    assert!(warnings.contains("material slot 30 (Slate"), "{v}");
    assert!(tstamp(&w.attrs, "1_0_0").is_null(), "{v}");
}

/// A dropped slot refused because a declared box still uses it (with --partial the rest lands)
/// keeps the stamp of a box main stopped declaring meanwhile: once the declared box is
/// repainted, the land that would empty the slot still reads the undeclared one.
#[test]
fn terrain_refused_slot_keeps_the_stamps_of_undeclared_boxes() {
    let slate = || slot_of("Slate", [0.5, 0.5, 0.5]);
    let w = TerrainLand::landed("ts-undeclared2", |t| {
        sculpt(t);
        t.slots.insert(30, slate());
        t.fill([0, 8, 0], [1, 9, 1], 30);
        t.fill([40, 8, 0], [41, 9, 1], 30);
    });
    w.wrote();
    std::fs::write(w.repo.join("world/terrain/terrain.json"), r#"{"ranges":["0_0_0..0_0_0"]}"#).unwrap();
    let slots = w.repo.join("world/terrain/slots.json");
    let was = std::fs::read_to_string(&slots).unwrap();
    let kept: Vec<&str> = was.lines().filter(|l| !l.contains("\"slot\":30")).collect();
    std::fs::write(&slots, kept.join("\n").replace("},\n  ]", "}\n  ]")).unwrap();
    git(&w.repo, &["commit", "-qam", "undeclare 1_0_0, drop slot 30"]);
    let (code, v, _) = w.land(&["--partial"]);
    assert_eq!((code, &lslots(&v)["refused"], w.live_slot(30)), (2, &json!([30]), slate()), "{v}");
    assert!(lslots(&v)["error"].as_str().unwrap().contains("terrain box 0_0_0 still uses it"), "{v}");
    assert!(tstamp(&w.attrs, "1_0_0").is_object(), "the undeclared box's stamp went while slot 30 waits: {v}");
    // box 0_0_0 repainted in main: it lands, but slot 30 stays for box 1_0_0's live voxels
    w.copy.lock().unwrap().terrain.fill([0, 8, 0], [1, 9, 1], 0);
    w.change("no slate", |t| drop(t.slots.remove(&30)));
    let (code, v, _) = w.land(&["--partial"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), &lslots(&v)["refused"], w.live_slot(30)), (2, "landed", &json!([30]), slate()), "{v}");
    assert!(lslots(&v)["error"].as_str().unwrap().contains("terrain box 1_0_0, which main no longer declares"), "{v}");
    assert_eq!(w.wrote(), ["paste 0_0_0"]);
}

#[test]
fn terrain_unmerged_adopt_lets_main_land() {
    let w = TerrainLand::landed("ta-unmerged", sculpt);
    let home_b = temp_home("ta-unmergedb");
    git(&home_b, &["clone", "-q", "-c", "core.autocrlf=false", "-b", "main", &w.repo.to_string_lossy(), "repo"]);
    let repo_b = gate::server::canonical(&home_b.join("repo")).unwrap();
    // a box main doesn't declare, painted with a slot of its own, adopted on a branch
    let mud = || slot_of("Mud", [0.3, 0.2, 0.1]);
    w.paint_live(|t| {
        t.slots.insert(40, mud());
        t.fill([96, 0, 0], [98, 1, 2], 40);
    });
    git(&w.repo, &["checkout", "-q", "-b", "card"]);
    let (code, v, _) = w.adopt(&["terrain:3_0_0"]);
    assert_eq!((code, v["terrain"]["slots"]["state"].as_str()), (0, Some("adopted")), "{v}");
    let stamp = slot_stamp(&w);
    git(&w.repo, &["checkout", "-q", "main"]);
    w.wrote();
    // code lands; the slots are left alone with a warning
    w.code("return 'b'\n");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lslots(&v)["state"].as_str(), v["landed"].as_str()), (0, Some("waits"), Some(&*w.head("main"))), "{v}");
    assert!(v["warnings"].to_string().contains("main doesn't contain"), "{v}");
    // from a PC that can't get the adopt commit too
    git(&repo_b, &["pull", "-q", "--ff-only"]);
    git(&repo_b, &["remote", "remove", "origin"]);
    std::fs::write(repo_b.join("out/A.luau"), "return 'c'\n").unwrap();
    git(&repo_b, &["commit", "-qam", "code from b"]);
    let rb = start(&home_b, &repo_b.join("default.project.json"));
    let _pb = Plugin::shared(&rb.base, &connect_place(&rb, &w.attrs, "PC-B"), w.shared.clone(), w.attrs.clone());
    let (code, v, _) = land(&rb, &repo_b, "PC-B", &[]);
    assert_eq!((code, lslots(&v)["state"].as_str()), (0, Some("waits")), "{v}");
    git(&w.repo, &["pull", "-q", "--ff-only", &repo_b.to_string_lossy(), "main"]);
    assert_eq!((slot_stamp(&w), w.live_slot(40), w.wrote()), (stamp, mud(), vec![]));
    // a slot main itself changed can't land before the merge: that refuses
    w.change("bluer", |t| drop(t.slots.insert(2, slot_of("Grass", [0.0, 0.0, 0.5]))));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lslots(&v)["state"].as_str()), (2, Some("refused")), "{v}");
    // landed past with --code-only, the slot main still waits for is named
    let (code, v, _) = w.land(&["--code-only"]);
    assert_eq!(code, 0, "{v}");
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lslots(&v)["state"].as_str()), (0, Some("waits")), "{v}");
    assert!(v["warnings"].to_string().contains("slot 2 (Grass RGB(51, 128, 26) there, Grass RGB(0, 0, 128) in main)"), "{v}");
    // main's table over the place's doesn't empty the adopted box's slot
    let (code, v, _) = w.land(&["--replace", "terrain:slots"]);
    assert_eq!((code, w.live_slot(40), w.wrote()), (0, mud(), vec!["slot 2".to_string()]), "{v}");
}

#[test]
fn terrain_slots_alone_show_in_text() {
    let w = TerrainLand::landed("ts-text", sculpt);
    let grass = |c: [f64; 3]| slot_of("Grass", c);
    w.paint_live(|t| drop(t.slots.insert(2, grass([0.0, 1.0, 0.0]))));
    w.change("blue grass", |t| drop(t.slots.insert(2, grass([0.0, 0.0, 1.0]))));
    for args in [&[][..], &["--dry-run"]] {
        let (code, out, err) = w.land_text(args);
        assert_eq!(code, 2, "{out} {err}");
        assert!(out.contains("terrain slots: refused") && out.contains("slot 2 was changed both in main") && out.contains("RGB(0, 255, 0)") && out.contains("--replace terrain:slots"), "{args:?}: {out} {err}");
    }
    let (code, out, err) = w.land_text(&["--replace", "terrain:slots"]);
    assert_eq!(code, 0, "{out} {err}");
    assert!(out.contains("terrain slots: landed") && out.contains("slot 2: Grass RGB(0, 255, 0) -> Grass RGB(0, 0, 255)"), "{out} {err}");
}

// ---------------------------------------------------------------------------------------------
// terrain voxels merged in a land (W8)

/// Someone's grass over the hill in box 0_0_0: 64 voxels, none main's tunnel or road touch.
fn grass_hill(t: &mut FakeTerrain) {
    t.fill([8, 4, 8], [12, 8, 12], 2);
}

/// A pit beside the tunnel in box 0_0_0: 16 voxels.
fn pit(t: &mut FakeTerrain) {
    t.fill([2, 0, 2], [4, 4, 4], 0);
}

#[test]
fn terrain_road_in_copy_and_live_grass_both_survive() {
    let w = TerrainLand::landed("tm-road", sculpt);
    w.wrote();
    w.paint_live(|t| {
        t.variants.insert("Road".into());
    });
    // a road in the copy, grass over the hill live
    w.change("road", |t| road(t, 16));
    w.paint_live(grass_hill);
    let (code, v, _) = w.land(&["--dry-run"]);
    let b = lbox(&v, "0_0_0");
    assert_eq!((code, b["state"].as_str(), b["action"].as_str(), b["toWrite"].as_u64(), b["written"].as_u64(), b["kept"].as_u64()), (0, Some("planned"), Some("merge"), Some(32), None, Some(64)), "{v}");
    let (code, out, err) = w.land_text(&["--dry-run"]);
    assert!(code == 0 && out.contains("terrain 0_0_0: planned (merge: 32 voxel(s) of main's to write, 64 painted live kept)"), "{out} {err}");
    assert!(w.wrote().is_empty());
    let (code, v, text) = w.land(&[]);
    let b = lbox(&v, "0_0_0");
    assert_eq!((code, b["state"].as_str(), b["merged"].as_bool(), b["written"].as_u64(), b["kept"].as_u64()), (0, Some("landed"), Some(true), Some(32), Some(64)), "{v}\n{text}");
    // the slot first, then only the road's voxels: the grass is still there
    assert_eq!(w.wrote(), ["slot 12", "merge 0_0_0 32"]);
    let mut want = gate::world::terrain::Vox::decode(&w.file("0_0_0.vox")).unwrap();
    let live = gate::world::terrain::Vox::decode(&w.live([0, 0, 0])).unwrap();
    for x in 8..12 {
        for y in 4..8 {
            for z in 8..12 {
                let i = gate::world::terrain::index(x, y, z);
                assert_eq!(live.material[i], 2, "the person's grass at ({x}, {y}, {z})");
                want.material[i] = 2;
            }
        }
    }
    assert_eq!(live, want, "main's road and the person's grass, nothing else");
    // stamped with main's blob as the base and what the place read back
    let s = tstamp(&w.attrs, "0_0_0");
    assert_eq!((s["vox"].as_str(), s["live"].as_str()), (Some(&*w.head("main:world/terrain/0_0_0.vox")), Some(&*gate::world::terrain::fp(&w.live([0, 0, 0])))));
    assert!(unsettled(&w).is_null());
}

#[test]
fn terrain_same_voxel_both_changed_refuses_with_bounds() {
    let w = TerrainLand::landed("tm-clash", sculpt);
    w.wrote();
    let was = record(&w.attrs);
    // main carves its tunnel; live painted those voxels rock, and a rock elsewhere
    w.change("tunnel and a pit in 1_0_0", |t| {
        tunnel(t);
        t.fill([40, 0, 10], [42, 4, 12], 0);
    });
    w.paint_live(|t| {
        t.fill([20, 0, 10], [24, 4, 14], 3);
        rock(t);
    });
    w.code("return 'clash'\n");
    let held = w.live([0, 0, 0]);
    for args in [&["--dry-run"][..], &[]] {
        let (code, v, _) = w.land(args);
        let b = lbox(&v, "0_0_0");
        assert_eq!((code, b["state"].as_str(), lstate(&v, "1_0_0").as_str()), (2, Some("refused"), "planned"), "{args:?} {v}");
        let c = &b["conflicts"];
        assert_eq!((c["count"].as_u64(), c["oursEmptyLiveRepainted"].as_u64()), (Some(64), Some(64)), "{v}");
        assert_eq!((&c["bounds"], &c["voxels"]), (&json!({"min": [80, 0, 40], "max": [96, 16, 56]}), &json!({"min": [20, 0, 10], "max": [23, 3, 13]})), "{v}");
        assert!(c["slots"].to_string().contains("slot 3 Rock"), "{v}");
        // nothing was written: the count is only the plan's
        assert_eq!((b["kept"].as_u64(), b["toWrite"].as_u64(), b["written"].as_u64()), (Some(8), Some(0), None), "{v}");
        let e = lerror(&v, "0_0_0");
        assert!(e.contains("64 voxel(s) were changed both in main and in the shared place") && e.contains("in studs (80, 0, 40) to (96, 16, 56)"), "{e}");
        assert!(e.contains("64 of them are empty in main where the place only repainted them") && e.contains("--take-ours terrain:0_0_0"), "{e}");
    }
    // one conflicted box refuses the whole land, code included
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("nothing written (code included): 1 terrain box(es) refused"), "{v}");
    assert_eq!((w.live([0, 0, 0]), w.wrote(), record(&w.attrs)), (held.clone(), vec![], was));
    // --partial lands the rest
    let (code, v, _) = w.land(&["--partial"]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lstate(&v, "1_0_0").as_str()), (2, "refused", "landed"), "{v}");
    assert_eq!((w.live([0, 0, 0]), w.wrote()), (held, vec!["paste 1_0_0".to_string()]));
}

#[test]
fn terrain_refused_merge_text_says_nothing_written() {
    let w = TerrainLand::landed("tm-clash-text", sculpt);
    w.wrote();
    // main carves its tunnel and a pit; live painted the tunnel's voxels rock
    w.change("tunnel and pit", |t| {
        tunnel(t);
        pit(t);
    });
    w.paint_live(|t| t.fill([20, 0, 10], [24, 4, 14], 3));
    let (code, out, err) = w.land_text(&[]);
    assert_eq!(code, 2, "{out} {err}");
    assert!(out.contains("terrain 0_0_0: refused (merge: 16 voxel(s) of main's to write, none written, 0 painted live kept, 64 changed on both sides)"), "{out} {err}");
    assert!(!out.contains("of main's written") && w.wrote().is_empty(), "{out} {err}");
}

#[test]
fn terrain_sculpted_kept_paint_takes_mains_slot_change() {
    let w = TerrainLand::landed("tm-sculpt-slot", sculpt);
    w.wrote();
    // the person smooths the rock hill: its voxels stay slot 3, only their occupancy changes
    w.paint_live(|t| {
        for x in 8..12 {
            for y in 4..8 {
                for z in 8..12 {
                    t.set([x, y, z], 3, 0.5, 0.0);
                }
            }
        }
    });
    // main makes the rock slot mud and carves its tunnel in the same box
    w.change("mud and tunnel", |t| {
        t.slots.insert(3, slot_of("Mud", [0.4, 0.4, 0.4]));
        tunnel(t);
    });
    let (code, v, _) = w.land(&[]);
    let b = lbox(&v, "0_0_0");
    assert_eq!((code, b["state"].as_str(), b["kept"].as_u64(), b["written"].as_u64(), lslots(&v)["state"].as_str()), (0, Some("landed"), Some(64), Some(64), Some("landed")), "{v}");
    // a repurpose is set after the boxes that keep paint landed
    assert_eq!(w.wrote(), ["merge 0_0_0 64", "slot 3"]);
    assert_eq!(w.live_slot(3)["material"], "Mud");
}

#[test]
fn terrain_identical_change_both_sides_is_clean() {
    let w = TerrainLand::landed("tm-same", sculpt);
    w.wrote();
    // both carved the same tunnel; main also a pit, live also a rock
    w.change("tunnel and pit", |t| {
        tunnel(t);
        pit(t);
    });
    w.paint_live(|t| {
        tunnel(t);
        rock(t);
    });
    let (code, v, _) = w.land(&[]);
    let b = lbox(&v, "0_0_0");
    assert_eq!((code, b["state"].as_str(), b["written"].as_u64(), b["kept"].as_u64(), b["conflicts"].is_null()), (0, Some("landed"), Some(16), Some(8), true), "{v}");
    assert_eq!(w.wrote(), ["merge 0_0_0 16"]);
    let p = w.shared.lock().unwrap();
    assert!(!p.terrain.voxels.contains_key(&[21, 1, 11]) && !p.terrain.voxels.contains_key(&[3, 1, 3]) && p.terrain.voxels.contains_key(&[0, 16, 0]));
    drop(p);
    // the same change alone on both sides: live is main's, stamped without a write
    w.change("a hole", |t| t.fill([30, 0, 30], [31, 1, 31], 0));
    w.paint_live(|t| t.fill([30, 0, 30], [31, 1, 31], 0));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["written"].as_u64()), (0, "landed", Some(0)), "{v}");
    assert!(w.wrote().is_empty());
}

#[test]
fn terrain_take_ours_writes_conflicting_voxels() {
    let w = TerrainLand::landed("tm-take", sculpt);
    w.wrote();
    w.change("tunnel", tunnel);
    w.paint_live(|t| {
        t.fill([20, 0, 10], [24, 4, 14], 3);
        rock(t);
    });
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (2, "refused"), "{v}");
    // names that aren't a declared box
    for (arg, why) in [("terrain:5_0_0", "doesn't declare terrain box 5_0_0"), ("terrain:x", "give terrain:<box>")] {
        let (code, v, _) = w.land(&["--take-ours", arg]);
        assert_eq!(code, 1, "{v}");
        assert!(v["error"].as_str().unwrap().contains(why), "{v}");
    }
    // with the person's yes: main's voxels where both changed, the person's rock kept
    let (code, v, _) = w.land(&["--take-ours", "terrain:0_0_0"]);
    let b = lbox(&v, "0_0_0");
    assert_eq!((code, b["state"].as_str(), b["tookOurs"].as_u64(), b["overEdits"].as_bool(), b["written"].as_u64(), b["kept"].as_u64()), (0, Some("landed"), Some(64), Some(true), Some(64), Some(8)), "{v}");
    assert_eq!(w.wrote(), ["merge 0_0_0 64"]);
    let p = w.shared.lock().unwrap();
    assert!(!p.terrain.voxels.contains_key(&[21, 1, 11]) && p.terrain.voxels.contains_key(&[0, 16, 0]), "the tunnel is main's, the rock the person's");
    drop(p);
    assert_eq!(tstamp(&w.attrs, "0_0_0")["vox"].as_str(), Some(&*w.head("main:world/terrain/0_0_0.vox")));
}

#[test]
fn terrain_live_paint_after_plan_aborts_box() {
    let w = TerrainLand::landed("tm-race", sculpt);
    w.wrote();
    w.change("tunnel", tunnel);
    w.paint_live(rock);
    let stamp = tstamp(&w.attrs, "0_0_0");
    // painted between the plan and the write: nothing of the box is written
    w.shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| p.terrain.fill([0, 20, 0], [1, 21, 1], 3)));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (2, "notApplied"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("changed since gate read it"), "{v}");
    assert!(w.wrote().is_empty() && w.shared.lock().unwrap().terrain.voxels.contains_key(&[21, 1, 11]), "nothing written");
    assert_eq!(tstamp(&w.attrs, "0_0_0"), stamp);
    // a write that throws partway: the box is put back whole, never half written
    let held = w.live([0, 0, 0]);
    w.shared.lock().unwrap().terrain.throw_after_runs = Some(3);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str()), (2, "notApplied"), "{v}");
    assert!(lerror(&v, "0_0_0").contains("put back as it was"), "{v}");
    assert_eq!((lbox(&v, "0_0_0")["toWrite"].as_u64(), lbox(&v, "0_0_0")["written"].as_u64()), (Some(64), None), "{v}");
    assert_eq!(w.live([0, 0, 0]), held);
    assert_eq!(tstamp(&w.attrs, "0_0_0"), stamp);
    // the next land merges the person's 9 voxels with main's tunnel
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["kept"].as_u64(), lbox(&v, "0_0_0")["written"].as_u64()), (0, "landed", Some(9), Some(64)), "{v}");
}

#[test]
fn terrain_next_land_leaves_kept_live_voxels() {
    let w = TerrainLand::landed("tm-next", sculpt);
    w.wrote();
    w.change("tunnel", tunnel);
    w.paint_live(rock);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["kept"].as_u64()), (0, "landed", Some(8)), "{v}");
    w.wrote();
    // main changes only the other box: the merged one isn't even read
    w.change("a pit in 1_0_0", |t| t.fill([40, 0, 10], [42, 4, 12], 0));
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, &v["world"]["terrain"]["pending"]), (0, &json!(["1_0_0"])), "{v}");
    assert_eq!(w.wrote(), ["paste 1_0_0"]);
    // main changes the merged box again: the rock is still the person's, kept again
    w.change("pit", pit);
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), lbox(&v, "0_0_0")["written"].as_u64(), lbox(&v, "0_0_0")["kept"].as_u64()), (0, "landed", Some(16), Some(8)), "{v}");
    assert_eq!(w.wrote(), ["merge 0_0_0 16"]);
    let p = w.shared.lock().unwrap();
    assert!(p.terrain.voxels.contains_key(&[0, 16, 0]) && !p.terrain.voxels.contains_key(&[3, 1, 3]) && !p.terrain.voxels.contains_key(&[21, 1, 11]));
    drop(p);
    // main makes the rock slot mud: the person's kept rock would change look with it, so the
    // slot waits (and with it the land)
    w.change("mud", |t| {
        t.slots.insert(3, slot_of("Mud", [0.4, 0.4, 0.4]));
        t.fill([6, 0, 6], [7, 1, 7], 0);
    });
    let (code, v, _) = w.land(&[]);
    assert_eq!((code, lstate(&v, "0_0_0").as_str(), &lslots(&v)["refused"]), (2, "planned", &json!([3])), "{v}");
    assert!(lslots(&v)["error"].as_str().unwrap().contains("terrain box 0_0_0 in the shared place holds voxels painted with that slot that this land leaves there"), "{v}");
    assert!(w.wrote().is_empty() && w.live_slot(3)["material"] == "Rock");
    // the kept rock is in no git file yet, though the place holds what the merge left: an adopt
    // takes it (that is how the person's paint gets into git), not "nothing to adopt"
    let (code, v, _) = w.adopt(&["terrain:0_0_0"]);
    assert_eq!((code, tbox(&v, "0_0_0")["state"].as_str()), (0, Some("adopted")), "{v}");
}

// ---------------------------------------------------------------------------------------------
// pull --from shared (R6, roadmap D15) and the live read under it (`gate::world::live`)

/// The owned shelf landed into a shared place (place 1) whose plugin pulls and reads live.
/// (Fields drop in order: the fake plugins stop before serve does, as locals would.)
struct Landed {
    _ps: Plugin,
    _pa: Plugin,
    repo: PathBuf,
    r: Running,
    shared: Arc<Mutex<Place>>,
    attrs: Attrs,
    copy: Arc<Mutex<Place>>,
}

fn landed_shelf(name: &str, features: &[&str]) -> Landed {
    landed_shelf_with(name, features, &["world"])
}

/// [`landed_shelf`], the copy's plugin saying `copy_features`.
fn landed_shelf_with(name: &str, features: &[&str], copy_features: &[&str]) -> Landed {
    let home = temp_home(name);
    let (repo, r, copy, pa) = owned_shelf_with(&home, copy_features);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let ps = Plugin::shared(&r.base, &connect_place_with(&r, &attrs, "PC-A", features), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("inserted")), "{v}");
    Landed { repo, r, shared, attrs, copy, _pa: pa, _ps: ps }
}

impl Landed {
    fn pull(&self, args: &[&str]) -> (i32, Value, String) {
        let mut a = vec!["world", "pull"];
        a.extend(args);
        a.extend(["--from", "shared"]);
        cli_env(&self.r, &self.repo, &a, &[("GATE_MACHINE", "PC-A")])
    }

    fn file(&self) -> Vec<u8> {
        std::fs::read(self.repo.join("world/units/shelf.rbxm")).unwrap()
    }

    /// The record attribute's text as it stands, and whether any lease is held.
    fn record_text(&self) -> (String, bool) {
        let a = self.attrs.lock().unwrap();
        let rec = a.iter().find(|(k, _)| k.starts_with("GateLanded_")).map(|(_, v)| v.clone()).unwrap_or_default();
        (rec, a.keys().any(|k| k.starts_with("GateLandLease_")))
    }
}

#[test]
fn world_pull_shared_live_edit_byte_equal() {
    let l = landed_shelf("pull-shared-edit", SHARED_FEATURES);
    let head = git(&l.repo, &["rev-parse", "HEAD"]);
    let (rec, _) = l.record_text();
    // a person recolours the sign in the shared Studio
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    let (code, v, text) = l.pull(&["shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v} {text}");
    assert!(units(&v)[0]["changes"].to_string().contains("Color"), "the change against the branch's file isn't listed: {v}");
    assert_eq!(l.file(), l.shared.lock().unwrap().unit_bytes("shelf"), "the file isn't the shared place's bytes");
    // the sidecars are what the place holds: the generator reference
    let refs = std::fs::read_to_string(l.repo.join("world/units/shelf.refs.json")).unwrap();
    assert!(refs.contains("ReplicatedStorage.Generators.Shelf"), "{refs}");
    // never stamped, never committed, the lease given back
    assert_eq!(l.record_text(), (rec, false), "the pull moved the record or kept the lease");
    assert_eq!(git(&l.repo, &["rev-parse", "HEAD"]), head, "the pull committed");
    assert!(git(&l.repo, &["status", "--porcelain"]).contains("world/units/shelf.rbxm"), "the pulled file isn't left for review");
    let w = v["warnings"].to_string();
    assert!(w.contains("gate world push shelf --force") && w.contains("nothing was committed"), "{v}");
    // pulling again: nothing new
    git(&l.repo, &["commit", "-qam", "pulled"]);
    let (code, v, _) = l.pull(&["shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("unchanged")), "{v}");
    assert!(!v["warnings"].to_string().contains("weren't what last landed"), "{v}");
    // the file is now ahead of the landed stamp: a pull over it says it replaced those changes
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(40, 50, 60)));
    let (code, v, _) = l.pull(&["shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    assert!(v["warnings"].to_string().contains("shelf: the worktree's files for it weren't what last landed"), "{v}");
}

/// The sidecars are the unit's too: a reference a person re-pointed is a pulled unit although the
/// bytes are the same, one whose target the shared place lacks stays recorded, and a branch whose
/// only change is a sidecar is told it was replaced.
#[test]
fn world_pull_shared_reports_and_keeps_references() {
    let l = landed_shelf("pull-shared-refs", SHARED_FEATURES);
    let refs_file = l.repo.join("world/units/shelf.refs.json");
    let landed = std::fs::read_to_string(&refs_file).unwrap();
    let (gens, oak) = {
        let mut p = l.shared.lock().unwrap();
        let gens = p.at("ReplicatedStorage.Generators");
        let oak = p.dom.insert(gens, InstanceBuilder::new("ModuleScript").with_name("Oak"));
        p.set("Workspace.Shelf", "Generator", Variant::Ref(oak));
        (gens, oak)
    };
    let before = l.file();
    let (code, v, _) = l.pull(&["shelf"]);
    let u = &units(&v)[0];
    assert_eq!((code, u["state"].as_str()), (0, Some("pulled")), "{v}");
    assert!(u["changes"].to_string().contains("Generator: ReplicatedStorage.Generators.Shelf -> ReplicatedStorage.Generators.Oak"), "{v}");
    assert_eq!(l.file(), before, "only the reference changed");
    assert!(std::fs::read_to_string(&refs_file).unwrap().contains("Generators.Oak"));
    assert!(!v["warnings"].to_string().contains("weren't what last landed"), "{v}");
    // committed, the branch's sidecar is ahead of the landed one: a pull over it says so
    git(&l.repo, &["commit", "-qam", "oak"]);
    {
        let mut p = l.shared.lock().unwrap();
        let shelf = p.at("ReplicatedStorage.Generators.Shelf");
        p.set("Workspace.Shelf", "Generator", Variant::Ref(shelf));
    }
    let (code, v, _) = l.pull(&["shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    assert_eq!(std::fs::read_to_string(&refs_file).unwrap(), landed);
    assert!(v["warnings"].to_string().contains("shelf: the worktree's files for it weren't what last landed"), "{v}");
    git(&l.repo, &["commit", "-qam", "shelf"]);
    // the generator is gone from the shared place, the reference empty with it: still recorded
    {
        let mut p = l.shared.lock().unwrap();
        p.dom.destroy(oak);
        p.dom.destroy(gens);
        p.set("Workspace.Shelf", "Generator", Variant::Ref(Ref::none()));
    }
    let (code, v, _) = l.pull(&["shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("unchanged")), "{v}");
    assert_eq!(std::fs::read_to_string(&refs_file).unwrap(), landed, "the recorded reference was dropped: {v}");
    assert!(v["warnings"].to_string().contains("isn't in the shared place"), "{v}");
}

/// A joint no land could make (its outside part isn't in the shared place) stays recorded, as a
/// reference there does; one a person deleted doesn't.
#[test]
fn world_pull_shared_keeps_a_joint_whose_outside_part_the_place_lacks() {
    let home = temp_home("pull-shared-joint");
    let (repo, r, _copy, _pa) = pulled_crate(&home);
    let shared = Arc::new(Mutex::new(Place::new()));
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place_with(&r, &attrs, "PC-A", SHARED_FEATURES), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, v["warnings"].to_string().contains("the joint wasn't made")), (0, true), "{v}");
    let file = repo.join("world/units/crate.joints.json");
    let landed = std::fs::read_to_string(&file).unwrap();
    assert!(landed.contains("Workspace.Dock.Post"), "{landed}");
    shared.lock().unwrap().set("Workspace.Crate.Lid", "Color", Variant::Color3uint8(Color3uint8::new(9, 9, 9)));
    let pull = || cli_env(&r, &repo, &["world", "pull", "crate", "--from", "shared"], &[("GATE_MACHINE", "PC-A")]);
    let (code, v, _) = pull();
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), landed, "the recorded joint was dropped: {v}");
    assert!(v["warnings"].to_string().contains("kept the recorded joint") && !units(&v)[0]["changes"].to_string().contains("joint"), "{v}");
    // the post is there, the joint isn't: nobody can tell that from a deleted one
    git(&repo, &["commit", "-qam", "lid"]);
    build_dock(&mut shared.lock().unwrap());
    let (code, v, _) = pull();
    assert_eq!((code, units(&v)[0]["state"].as_str(), file.exists()), (0, Some("pulled"), false), "{v}");
}

/// A unit a person moved: the pull says the next land refuses it, and with units.json's path
/// changed the land finds it already there.
#[test]
fn world_pull_shared_of_a_moved_unit_says_what_the_next_land_needs() {
    let l = landed_shelf("pull-shared-moved", SHARED_FEATURES);
    {
        let mut p = l.shared.lock().unwrap();
        let (ws, shelf) = (p.at("Workspace"), p.at("Workspace.Shelf"));
        let map = p.dom.insert(ws, InstanceBuilder::new("Folder").with_name("Map"));
        p.dom.transfer_within(shelf, map);
        p.set("Workspace.Map.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    }
    let (code, v, _) = l.pull(&["shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    let w = v["warnings"].to_string();
    assert!(w.contains("at Workspace.Map.Shelf, not at Workspace.Shelf") && w.contains("every gate land refuses it") && !w.contains("finds nothing to do"), "{v}");
    git(&l.repo, &["commit", "-qam", "pulled"]);
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    let f = l.repo.join("world/units.json");
    std::fs::write(&f, std::fs::read_to_string(&f).unwrap().replace("Workspace.Shelf", "Workspace.Map.Shelf")).unwrap();
    git(&l.repo, &["commit", "-qam", "moved"]);
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("alreadyThere")), "{v}");
}

/// The world folder is checked again after the wait for another land's lease.
#[test]
fn world_pull_shared_refuses_a_folder_edited_during_the_wait() {
    let l = landed_shelf("pull-shared-wait-dirty", SHARED_FEATURES);
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    let lease = {
        let mut a = l.attrs.lock().unwrap();
        let name = a.keys().find(|k| k.starts_with("GateLanded_")).unwrap().replace("GateLanded_", "GateLandLease_");
        a.insert(name.clone(), json!({"holder": "PC-B", "landId": "other", "until": 9.0e9}).to_string());
        name
    };
    let (attrs, file) = (l.attrs.clone(), l.repo.join("world/units/shelf.rbxm"));
    let edit = std::thread::spawn(move || {
        // long enough for the pull to have passed its first check and wait
        std::thread::sleep(Duration::from_secs(3).mul_f64(scale()));
        std::fs::write(&file, b"mine").unwrap();
        attrs.lock().unwrap().remove(&lease);
    });
    let (code, v, _) = l.pull(&["shelf", "--wait", "60"]);
    edit.join().unwrap();
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("uncommitted"), "{v}");
    assert_eq!(l.file(), b"mine", "the pull wrote over an edit made while it waited");
    assert!(!l.record_text().1, "the lease wasn't given back");
}

#[test]
fn world_pull_shared_next_land_is_noop() {
    let l = landed_shelf("pull-shared-noop", SHARED_FEATURES);
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    let (code, v, _) = l.pull(&["shelf"]);
    assert_eq!(code, 0, "{v}");
    git(&l.repo, &["commit", "-qam", "world: pull shelf from place 1"]);
    let before = l.shared.lock().unwrap().unit_bytes("shelf");
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &[]);
    let u = &world_units(&v)[0];
    assert_eq!((code, u["state"].as_str()), (0, Some("alreadyThere")), "{v}");
    assert_eq!(l.shared.lock().unwrap().unit_bytes("shelf"), before, "the land wrote into the unit");
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &[]);
    assert_eq!((code, v["state"].as_str()), (0, Some("alreadyLanded")), "{v}");
}

#[test]
fn world_pull_shared_hand_added_part_not_inserted_twice() {
    let l = landed_shelf("pull-shared-added", SHARED_FEATURES);
    let lamp = {
        let mut p = l.shared.lock().unwrap();
        let shelf = p.at("Workspace.Shelf");
        p.dom.insert(shelf, part("Lamp", [0.0, 8.0, 0.0], [255, 255, 0]))
    };
    let (code, v, _) = l.pull(&["shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str(), units(&v)[0]["idsSet"].as_u64()), (0, Some("pulled"), Some(1)), "{v}");
    let gid = gid_of(&l.shared.lock().unwrap().dom, lamp).expect("the hand-added part got no GateId in the shared place");
    let file = gate::world::tree::Tree::read(&l.file()).unwrap();
    assert!(file.nodes.iter().any(|n| n.name == "Lamp" && n.gid.as_deref() == Some(gid.as_str())), "the file lacks the lamp with its id");
    assert_eq!(l.file(), l.shared.lock().unwrap().unit_bytes("shelf"));
    git(&l.repo, &["commit", "-qam", "lamp"]);
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("alreadyThere")), "{v}");
    assert_eq!(children_named(&l.shared, "Workspace.Shelf", "Lamp").len(), 1, "the lamp was inserted twice");
}

#[test]
fn world_pull_shared_waits_on_held_lease() {
    let l = landed_shelf("pull-shared-lease", SHARED_FEATURES);
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    let before = l.file();
    let (rec, _) = l.record_text();
    let lease = {
        let mut a = l.attrs.lock().unwrap();
        let name = a.keys().find(|k| k.starts_with("GateLanded_")).unwrap().replace("GateLanded_", "GateLandLease_");
        a.insert(name.clone(), json!({"holder": "PC-B", "landId": "other", "until": 9.0e9}).to_string());
        name
    };
    let (code, v, _) = l.pull(&["shelf", "--wait", "0"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("holds the lease") && v["error"].as_str().unwrap().contains("pull again"), "{v}");
    assert_eq!(l.file(), before, "a refused pull wrote the file");
    assert!(l.attrs.lock().unwrap()[&lease].contains("other"), "the pull took another land's lease");
    // the land is done: the pull goes through
    l.attrs.lock().unwrap().remove(&lease);
    let (code, v, _) = l.pull(&["shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    assert_eq!(l.record_text(), (rec, false));
}

#[test]
fn world_pull_shared_refuses_dirty_folder() {
    let l = landed_shelf("pull-shared-dirty", SHARED_FEATURES);
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    std::fs::write(l.repo.join("world/notes.txt"), "mine\n").unwrap();
    let before = l.file();
    let (code, v, _) = l.pull(&["shelf"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("uncommitted"), "{v}");
    assert_eq!(l.file(), before);
    assert!(!l.record_text().1, "a refused pull took the lease");
    // names are needed, and terrain doesn't pull from the shared place
    std::fs::remove_file(l.repo.join("world/notes.txt")).unwrap();
    let (code, v, _) = l.pull(&[]);
    assert!(code == 1 && v["error"].as_str().unwrap().contains("takes the unit ids"), "{v}");
    let (code, v, _) = l.pull(&["terrain:0_0_0"]);
    assert!(code == 1 && v["error"].as_str().unwrap().contains("gate world adopt terrain:0_0_0 --shared"), "{v}");
}

#[test]
fn world_pull_shared_refuses_duplicate_ids() {
    let l = landed_shelf("pull-shared-dups", SHARED_FEATURES);
    let lamp = {
        let mut p = l.shared.lock().unwrap();
        let shelf = p.at("Workspace.Shelf");
        // a person's Ctrl+D of the sign (its GateId came along) and a new part beside it
        let sign = p.at("Workspace.Shelf.Sign");
        let attrs = p.dom.get_by_ref(sign).unwrap().properties.get(&ustr("Attributes")).cloned().unwrap();
        p.dom.insert(shelf, part("Sign", [0.0, 6.0, 0.0], [200, 0, 0]).with_property("Attributes", attrs));
        p.dom.insert(shelf, part("Lamp", [0.0, 8.0, 0.0], [255, 255, 0]))
    };
    let before = l.file();
    let (code, v, _) = l.pull(&["shelf"]);
    let u = &units(&v)[0];
    assert_eq!((code, u["state"].as_str()), (2, Some("refused")), "{v}");
    assert_eq!(u["refused"].as_array().unwrap().len(), 2, "{v}");
    assert!(u["refused"].to_string().contains("Ctrl+D"), "{v}");
    assert_eq!(gid_of(&l.shared.lock().unwrap().dom, lamp), None, "a refused pull wrote an id into the shared place");
    assert_eq!(l.file(), before);
    assert!(!l.record_text().1, "the lease wasn't given back");
}

/// Refused for content that isn't uploaded before any id goes into the shared place.
#[test]
fn world_pull_shared_refuses_unuploaded_content_before_any_id() {
    let l = landed_shelf("pull-shared-made", SHARED_FEATURES);
    let lamp = {
        let mut p = l.shared.lock().unwrap();
        let shelf = p.at("Workspace.Shelf");
        let bowl = p.dom.insert(shelf, InstanceBuilder::new("MeshPart").with_name("Bowl"));
        p.editable.insert(bowl, "MeshContent".into());
        p.dom.insert(shelf, part("Lamp", [0.0, 8.0, 0.0], [255, 255, 0]))
    };
    let (before, file) = (snapshot(&l.shared), l.file());
    let (code, v, _) = l.pull(&["shelf"]);
    let u = &units(&v)[0];
    assert_eq!((code, u["state"].as_str(), u["unuploaded"][0]["path"].as_str()), (2, Some("refused"), Some("Shelf.Bowl")), "{v}");
    assert!(u["error"].as_str().unwrap().contains("made in the shared place's Studio"), "{v}");
    assert_eq!(gid_of(&l.shared.lock().unwrap().dom, lamp), None, "a refused pull wrote an id into the shared place");
    assert!(snapshot(&l.shared) == before && l.file() == file);
    assert!(!l.record_text().1, "the lease wasn't given back");
}

#[test]
fn world_pull_shared_refuses_older_plugin_and_unlanded_unit() {
    let without: Vec<&str> = SHARED_FEATURES.iter().copied().filter(|f| *f != "pullShared" && *f != "liveRead").collect();
    let l = landed_shelf("pull-shared-old", &without);
    let (code, v, _) = l.pull(&["shelf"]);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("gate plugin install") && v["error"].as_str().unwrap().contains("--from shared"), "{v}");
    assert!(!l.record_text().1, "the lease wasn't given back");
    // the live read refuses too, while gate land's own reads keep working with this plugin
    let e = gate::world::live::read_shared(l.r.port, 1, &[gate::world::live::LiveSpec::unit("shelf", "Workspace.Shelf")], None).unwrap_err();
    assert!(e.contains("gate plugin install") && e.contains("live read"), "{e}");
    // a declared unit no land stamped: adopt's job, refused before any job
    let file = l.repo.join("world/units.json");
    let mut decls: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    decls.push(json!({"id": "loose", "path": "Workspace.Loose", "class": "Model"}));
    std::fs::write(&file, serde_json::to_string(&decls).unwrap()).unwrap();
    git(&l.repo, &["commit", "-qam", "declare loose"]);
    let (code, v, _) = l.pull(&["loose"]);
    assert_eq!(code, 2, "{v}");
    assert!(v["error"].as_str().unwrap().contains("isn't stamped") && v["error"].as_str().unwrap().contains("gate world adopt loose --shared"), "{v}");
    assert!(!l.record_text().1, "the lease wasn't given back");
}

#[test]
fn world_live_read_shared_gives_bytes_sidecars_and_budget() {
    use gate::world::live::{read_shared, Budget, LiveSpec, LiveUnit};
    let l = landed_shelf("live-read", SHARED_FEATURES);
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    let (rec, _) = l.record_text();
    let units = [LiveSpec::unit("shelf", "Workspace.Shelf"), LiveSpec::unit("nope", "Workspace.Nope"), LiveSpec { id: "gens".into(), path: "ReplicatedStorage.Generators".into(), by_path: true }];
    let got = read_shared(l.r.port, 1, &units, Some(gate::world::live::BUDGET)).unwrap();
    let LiveUnit::Found(f) = &got[0] else { panic!("{:?}", got[0]) };
    assert_eq!(f.bytes, l.shared.lock().unwrap().unit_bytes("shelf"));
    assert_eq!((f.path.as_str(), f.refs.len(), f.joints.len()), ("Workspace.Shelf", 1, 0), "{f:?}");
    assert!(matches!(&got[1], LiveUnit::Missing { .. }), "{:?}", got[1]);
    assert!(matches!(&got[2], LiveUnit::Found(g) if g.path == "ReplicatedStorage.Generators"), "{:?}", got[2]);
    // over the budget: not serialized
    let got = read_shared(l.r.port, 1, &units[..1], Some(Budget { instances: 1, bytes: 1 << 30 })).unwrap();
    assert!(matches!(&got[0], LiveUnit::OverBudget { what, count: 6, limit: 1, .. } if what == "instances"), "{:?}", got[0]);
    // it read only: no ids, no marks, nothing in the record
    assert!(l.shared.lock().unwrap().unit_root("gens").is_empty());
    assert_eq!(l.record_text(), (rec, false));
}

/// The world mirror (W9, src/world/mirror.rs) with the fake shared plugin: a land's own write
/// reaches `studio/1` tagged as the land's (no live-changed event), and a person's edit after it
/// as Studio's exact bytes with a live-changed event.
#[test]
fn world_mirror_tags_a_lands_write_and_commits_a_persons_edit_byte_equal() {
    check_world_mirror(false);
}

#[test]
fn accessory_settle_skips_mirror_commit_and_second_land_but_recolor_commits() {
    check_world_mirror(true);
}

fn add_hair(p: &mut Place) {
    let shelf = p.at("Workspace.Shelf");
    let model = p.dom.insert(shelf, InstanceBuilder::new("Model").with_name("Character"));
    p.dom.insert(model, InstanceBuilder::new("Humanoid"));
    let head = p.dom.insert(model, part("Head", [0.0, 4.0, 0.0], [1, 2, 3]));
    let hair = p.dom.insert(model, InstanceBuilder::new("Accessory").with_name("Hair"));
    let handle = p.dom.insert(hair, part("Handle", [0.0, 4.0, 0.0], [4, 5, 6]).with_property("Transparency", 0.0_f32));
    for parent in [head, handle] {
        p.dom.insert(parent, InstanceBuilder::new("Attachment").with_name("HairAttachment").with_property("CFrame", CFrame::identity()));
    }
}

const HANDLE: &str = "Workspace.Shelf.Character.Hair.Handle";

fn attach_hair(p: &mut Place) {
    let handle = p.at(HANDLE);
    let a = p.at(&format!("{HANDLE}.HairAttachment"));
    let b = p.at("Workspace.Shelf.Character.Head.HairAttachment");
    p.set(HANDLE, "CFrame", Variant::CFrame(CFrame::new(Vector3::new(2.5e-4, 4.0, 0.0), Matrix3::identity())));
    p.dom.insert(handle, InstanceBuilder::new("RigidConstraint").with_name("AccessoryRigidConstraint").with_property("Attachment0", a).with_property("Attachment1", b));
}

#[test]
fn unstamped_accessory_accepts_only_a_valid_attach() {
    let home = temp_home("hair");
    let (repo, r, copy, _pa) = owned_shelf(&home);
    add_hair(&mut copy.lock().unwrap());
    pull_and_commit(&r, &repo, "hair");
    let (shared, _attrs, _ps) = shared_place(&r);
    {
        let mut p = shared.lock().unwrap();
        add_generator(&mut p);
        paste(&mut p, &repo, "shelf", "Workspace");
        attach_hair(&mut p);
        p.set(HANDLE, "Transparency", Variant::Float32(0.5));
    }
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (2, Some("refused")), "{v}");
    shared.lock().unwrap().set(HANDLE, "Transparency", Variant::Float32(0.0));
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("alreadyThere")), "{v}");
}

fn check_world_mirror(accessory: bool) {
    let home = temp_home("world-mirror");
    let (repo, project) = land_repo(&home, "repo");
    // switched on in the project serve binds to the place (read when the shared Studio connects)
    let text = std::fs::read_to_string(&project).unwrap().replace(r#""gate":{"world":"world"}"#, r#""gate":{"world":"world","worldMirror":true}"#);
    assert!(text.contains("worldMirror"));
    std::fs::write(&project, text).unwrap();
    git(&repo, &["commit", "-qam", "mirror on"]);
    let mdir = home.join("mirror");
    let mirror = gate::mirror::Mirror::new(&mdir);
    mirror.ensure_repo().unwrap();
    set_test_config(&mdir, "false");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let r = start_with(&home, &project, Some(mirror));
    let copy = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = copy.lock().unwrap();
        let g = add_generator(&mut p);
        build_shelf(&mut p, g);
        if accessory {
            add_hair(&mut p);
        }
    }
    let _pa = Plugin::run(&r.base, &connect(&r, "a", &["world"]), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Shelf", "--owned"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "shelf"]);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let mut features = SHARED_FEATURES.to_vec();
    features.push("worldMirror");
    let session = connect_place_with(&r, &attrs, "PC-A", &features);
    let _ps = Plugin::shared(&r.base, &session, shared.clone(), attrs.clone());
    // Studio settles the sign a hair away after the land wrote it (and after the stamp's bytes)
    let settled = CFrame::new(Vector3::new(2.5e-4, 4.0, 0.0), Matrix3::identity());
    shared.lock().unwrap().after_write.push(Box::new(move |p: &mut Place| p.set("Workspace.Shelf.Sign", "CFrame", Variant::CFrame(settled))));
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("inserted")), "{v}");
    let sha = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    let rec = record(&attrs);
    let repo_id = attrs.lock().unwrap().keys().find_map(|k| k.strip_prefix("GateLanded_").map(String::from)).unwrap();
    // the plugin saw the land write the unit (as the real one would, from its signals)
    let ga = json!(attrs.lock().unwrap().clone());
    let dirty = |r: &Running| {
        let ga = json!(attrs.lock().unwrap().clone());
        let (code, v) = post(&r.base, "/gate/scripts", json!({"session": session, "worldDirty": ["shelf"], "gateAttrs": ga}));
        assert_eq!(code, 200, "{v}");
        v
    };
    let answer = dirty(&r);
    assert_eq!(answer["worldMirror"]["units"], json!([{"id": "shelf", "path": "Workspace.Shelf"}]), "{answer} {ga}");
    let mgit = |args: &[&str]| git(&mdir, args);
    let has_unit = || mgit(&["ls-tree", "-r", "--name-only", "studio/1"]).contains("world/units/shelf.rbxm");
    let t = std::time::Instant::now();
    while !has_unit() {
        assert!(t.elapsed() < Duration::from_secs(6).mul_f64(scale()), "the land's write never reached the mirror");
        std::thread::sleep(Duration::from_millis(50));
    }
    let msg = mgit(&["log", "-1", "--format=%B", "studio/1", "--", "world"]);
    assert!(msg.contains(&format!("Gate-Land: {repo_id} {sha}")) && !msg.contains("Gate-Live-Changed"), "a land's own write was mirrored as a person's edit: {msg} (record {rec})");
    assert_eq!(git_bytes(&mdir, &["cat-file", "blob", "studio/1:world/units/shelf.rbxm"]), shared.lock().unwrap().unit_bytes("shelf"));
    assert!(!get(&r.base, "/gate/events?since=0").to_string().contains("live-changed"));
    let commits = |n: &str| mgit(&["rev-list", "--count", "studio/1", "--", "world"]).trim() == n;
    if accessory {
        attach_hair(&mut shared.lock().unwrap());
        dirty(&r);
        let t = std::time::Instant::now();
        loop {
            let status = get(&r.base, "/gate/status");
            let unit = &status["places"][0]["worldMirror"]["units"]["shelf"];
            if unit["state"] == "same" {
                break;
            }
            assert!(unit["state"] != "mirrored" && t.elapsed() < Duration::from_secs(6).mul_f64(scale()), "{status}");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(commits("1"), "Studio attaching the hair made a commit");
        // Force a second comparison even though main's file hasn't changed.
        let (code, v, _) = land(&r, &repo, "PC-A", &["--replace", "shelf"]);
        assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("alreadyThere")), "{v}");
    }
    let recolored = if accessory { HANDLE } else { "Workspace.Shelf.Sign" };
    shared.lock().unwrap().set(recolored, "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    dirty(&r);
    let t = std::time::Instant::now();
    while !commits("2") {
        assert!(t.elapsed() < Duration::from_secs(6).mul_f64(scale()), "the person's edit never reached the mirror");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(git_bytes(&mdir, &["cat-file", "blob", "studio/1:world/units/shelf.rbxm"]), shared.lock().unwrap().unit_bytes("shelf"), "not the shared place's bytes");
    let msg = mgit(&["log", "-1", "--format=%B", "studio/1", "--", "world"]);
    assert!(msg.contains("changed live") && msg.contains("Gate-Live-Changed: shelf") && msg.contains("Color"), "{msg}");
    assert!(get(&r.base, "/gate/events?since=0").to_string().contains("live-changed Shared (1): shelf"));
    if accessory {
        return;
    }
    // the record never moved: the mirror only reads
    assert_eq!(record(&attrs), rec);
    // a person fades the sign, and before the mirror reads it a land merges main's change over it:
    // the commit is the land's and the person's
    shared.lock().unwrap().set("Workspace.Shelf.Sign", "Transparency", Variant::Float32(0.5));
    {
        let mut p = copy.lock().unwrap();
        let sign = p.at("Workspace.Shelf.Sign");
        set_attr(&mut p.dom, sign, "Text", Some(Variant::String("Open".into())));
    }
    pull_and_commit(&r, &repo, "text");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("merged")), "{v}");
    let live = record(&attrs)["world"]["mirror"]["shelf"]["live"].to_string();
    assert!(live.contains(".Transparency") && live.contains(".Color") && !live.contains("@Text"), "{live}");
    dirty(&r);
    let t = std::time::Instant::now();
    while !commits("3") {
        assert!(t.elapsed() < Duration::from_secs(6).mul_f64(scale()), "the merged land never reached the mirror");
        std::thread::sleep(Duration::from_millis(50));
    }
    let msg = mgit(&["log", "-1", "--format=%B", "studio/1", "--", "world"]);
    assert!(msg.contains("as gate land wrote them") && msg.contains("Gate-Land: ") && msg.contains("Gate-Live-Changed: shelf"), "{msg}");
    // main changes again: the edits it keeps are on the branch already, so it is the land's alone
    {
        let mut p = copy.lock().unwrap();
        let sign = p.at("Workspace.Shelf.Sign");
        set_attr(&mut p.dom, sign, "Text", Some(Variant::String("Shut".into())));
    }
    pull_and_commit(&r, &repo, "text again");
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("merged")), "{v}");
    dirty(&r);
    let t = std::time::Instant::now();
    while !commits("4") {
        assert!(t.elapsed() < Duration::from_secs(6).mul_f64(scale()), "the second land never reached the mirror");
        std::thread::sleep(Duration::from_millis(50));
    }
    let msg = mgit(&["log", "-1", "--format=%B", "studio/1", "--", "world"]);
    assert!(msg.contains("Gate-Land: ") && !msg.contains("Gate-Live-Changed"), "an edit already mirrored was reported again: {msg}");
}

// ---------------------------------------------------------------------------------------------
// gate copy refresh --paths (roadmap copy-refresh, D18: the live shared place is the source)

const REFRESH_COPY: &[&str] = &["world", "refreshPaths"];

impl Landed {
    fn refresh(&self, args: &[&str]) -> (i32, Value, String) {
        let mut a = vec!["copy", "refresh", "a"];
        a.extend(args);
        cli(&self.r, &self.repo, &a)
    }

    /// The copy's serialization of the subtree at `path`.
    fn copy_bytes(&self, path: &str) -> Vec<u8> {
        let p = self.copy.lock().unwrap();
        serialize(&p.dom, p.at(path))
    }
}

/// The copy and the shared place each hold a loose part next to the shelf.
fn add_loose(p: &Mutex<Place>, color: [u8; 3]) {
    let mut p = p.lock().unwrap();
    let ws = p.at("Workspace");
    p.dom.insert(ws, part("Loose", [9.0, 0.0, 0.0], color));
}

#[test]
fn copy_refresh_paths_swaps_one_unit_rest_untouched() {
    let l = landed_shelf_with("refresh-paths-swap", SHARED_FEATURES, REFRESH_COPY);
    add_loose(&l.copy, [1, 1, 1]);
    add_loose(&l.shared, [2, 2, 2]);
    // a person recolours the shelf's sign in the shared Studio, and changes the generator folder
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    {
        let mut p = l.shared.lock().unwrap();
        let gens = p.at("ReplicatedStorage.Generators");
        p.dom.insert(gens, InstanceBuilder::new("ModuleScript").with_name("Extra"));
    }
    let file = l.file();
    let (loose, gens) = (l.copy_bytes("Workspace.Loose"), l.copy_bytes("ReplicatedStorage.Generators"));
    let (code, v, text) = l.refresh(&["--paths", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("refreshed")), "{v} {text}");
    assert_eq!((v["paths"].as_bool(), v["from"].as_str(), units(&v).len()), (Some(true), Some("shared"), 1), "{v}");
    // the copy's shelf is the shared place's, byte for byte, and stamped as gate's own
    let shelf = l.copy.lock().unwrap().unit_bytes("shelf");
    assert_eq!(shelf, l.shared.lock().unwrap().unit_bytes("shelf"), "the copy's shelf isn't the shared one");
    assert_eq!(sign_color(&l.copy), Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    assert_eq!(l.copy.lock().unwrap().stamps.get("shelf"), Some(&fingerprint(&shelf)), "the refreshed unit isn't stamped");
    // the rest of the copy is untouched: its own loose part, its generators (not the shared ones)
    assert_eq!((l.copy_bytes("Workspace.Loose"), l.copy_bytes("ReplicatedStorage.Generators")), (loose, gens), "something besides the shelf changed");
    // the generator reference still points into the copy
    let p = l.copy.lock().unwrap();
    assert_eq!(ref_prop(&p, "Workspace.Shelf", "Generator"), p.at("ReplicatedStorage.Generators.Shelf"));
    drop(p);
    // the worktree's file isn't touched, and the warning says how to take it in
    assert_eq!(l.file(), file);
    assert!(v["warnings"].to_string().contains("gate world pull shelf"), "{v}");
    // again: nothing new
    let (code, v, _) = l.refresh(&["--paths", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("unchanged")), "{v}");
}

#[test]
fn copy_refresh_paths_refuses_a_unit_edited_in_the_copy_unless_force() {
    let l = landed_shelf_with("refresh-paths-dirty", SHARED_FEATURES, REFRESH_COPY);
    l.copy.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(7, 7, 7)));
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    let (code, v, _) = l.refresh(&["--paths", "shelf"]);
    let u = &units(&v)[0];
    assert_eq!((code, u["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(u["error"].as_str().unwrap().contains("gate world pull shelf") && u["changes"].to_string().contains("Color"), "{v}");
    assert_eq!(sign_color(&l.copy), Variant::Color3uint8(Color3uint8::new(7, 7, 7)), "a refused refresh changed the copy");
    let (code, v, _) = l.refresh(&["--paths", "shelf", "--force"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("refreshed")), "{v}");
    assert_eq!(sign_color(&l.copy), Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    // never pulled or pushed in the copy (no stamp): an edit is what differs from the worktree's file
    l.copy.lock().unwrap().stamps.clear();
    l.copy.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(8, 8, 8)));
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(40, 50, 60)));
    let (code, v, _) = l.refresh(&["--paths", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "an unstamped copy edit was replaced: {v}");
    assert_eq!(sign_color(&l.copy), Variant::Color3uint8(Color3uint8::new(8, 8, 8)));
}

/// A unit the copy holds unmarked (made before the shared place adopted it) is compared with the
/// worktree's file before it is replaced.
#[test]
fn copy_refresh_paths_refuses_edits_in_a_unit_the_copy_never_marked() {
    let l = landed_shelf_with("refresh-paths-unmarked", SHARED_FEATURES, REFRESH_COPY);
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    let unmark = || {
        let mut p = l.copy.lock().unwrap();
        p.stamps.clear();
        let root = p.at("Workspace.Shelf");
        for x in subtree(&p.dom, root) {
            set_attr(&mut p.dom, x, "GateId", None);
            set_attr(&mut p.dom, x, "GateUnit", None);
            p.dom.get_by_ref_mut(x).unwrap().properties.remove(&ustr("Tags"));
        }
        assert!(p.unit_root("shelf").is_empty());
    };
    unmark();
    l.copy.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(7, 7, 7)));
    let (code, v, _) = l.refresh(&["--paths", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    assert_eq!(sign_color(&l.copy), Variant::Color3uint8(Color3uint8::new(7, 7, 7)), "an edit in an unmarked unit was replaced");
    let (code, v, _) = l.refresh(&["--paths", "shelf", "--force"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("refreshed")), "{v}");
    assert_eq!(l.copy.lock().unwrap().unit_root("shelf").len(), 1, "the swapped unit takes the marks");
    // another unit's mark at the path: refused, also with --force
    unmark();
    {
        let mut p = l.copy.lock().unwrap();
        let root = p.at("Workspace.Shelf");
        set_attr(&mut p.dom, root, "GateUnit", Some(Variant::String("other".into())));
    }
    let (code, v, _) = l.refresh(&["--paths", "shelf", "--force"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(units(&v)[0]["error"].as_str().unwrap().contains("marked as unit other"), "{v}");
    // unmarked and as the worktree's file has it: nothing to lose, swapped without --force
    unmark();
    l.copy.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(200, 0, 0)));
    let (code, v, _) = l.refresh(&["--paths", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("refreshed")), "{v}");
}

/// Content that isn't uploaded: the shared place's is refused before the copy is touched (it
/// would arrive empty), the copy's own counts as an edit (its fingerprint can't show it).
#[test]
fn copy_refresh_paths_refuses_content_that_isnt_uploaded() {
    let l = landed_shelf_with("refresh-paths-made", SHARED_FEATURES, REFRESH_COPY);
    add_loose(&l.copy, [1, 1, 1]);
    add_loose(&l.shared, [2, 2, 2]);
    let make = |p: &Mutex<Place>, at: &str| {
        let mut p = p.lock().unwrap();
        let x = p.at(at);
        p.editable.insert(x, "MeshContent".into());
        x
    };
    let (sign, loose) = (make(&l.shared, "Workspace.Shelf.Sign"), make(&l.shared, "Workspace.Loose"));
    let before = snapshot(&l.copy);
    // the shelf serializes alike on both sides: still refused, never "unchanged"
    let (code, v, _) = l.refresh(&["--paths", "shelf,Workspace.Loose", "--force"]);
    assert_eq!((code, units(&v)[0]["state"].as_str(), units(&v)[1]["state"].as_str()), (2, Some("refused"), Some("refused")), "{v}");
    let e = units(&v)[0]["error"].as_str().unwrap();
    assert!(e.contains("Object MeshContent at Shelf.Sign") && e.contains("made in the shared place's Studio") && e.contains("the copy was left as it is"), "{v}");
    assert_eq!(units(&v)[1]["unuploaded"][0]["path"], "Loose", "{v}");
    assert!(snapshot(&l.copy) == before, "a refused refresh changed the copy");
    {
        let mut p = l.shared.lock().unwrap();
        p.editable.remove(&sign);
        p.editable.remove(&loose);
    }
    // the copy's own: refused until uploaded, or --force
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10, 20, 30)));
    make(&l.copy, "Workspace.Shelf.Sign");
    let (code, v, _) = l.refresh(&["--paths", "shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    assert!(units(&v)[0]["error"].as_str().unwrap().contains("gate world assets shelf"), "{v}");
    assert!(snapshot(&l.copy) == before, "a refused refresh changed the copy");
    let (code, v, _) = l.refresh(&["--paths", "shelf", "--force"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("refreshed")), "{v}");
}

/// A named unit that isn't swapped (unchanged) still has its references into a path swapped in
/// the same command pointed again.
#[test]
fn copy_refresh_paths_points_an_unchanged_named_unit_at_what_was_swapped() {
    let l = landed_shelf_with("refresh-paths-unchanged-refs", SHARED_FEATURES, REFRESH_COPY);
    {
        let mut p = l.shared.lock().unwrap();
        let gens = p.at("ReplicatedStorage.Generators");
        p.dom.insert(gens, InstanceBuilder::new("ModuleScript").with_name("Extra"));
    }
    let (code, v, _) = l.refresh(&["--paths", "ReplicatedStorage.Generators,shelf"]);
    assert_eq!((code, units(&v)[0]["state"].as_str(), units(&v)[1]["state"].as_str()), (0, Some("refreshed"), Some("unchanged")), "{v}");
    let p = l.copy.lock().unwrap();
    assert_eq!(ref_prop(&p, "Workspace.Shelf", "Generator"), p.at("ReplicatedStorage.Generators.Shelf"), "the shelf still points at the module the swap took away");
}

/// References and joints to outside the unit aren't in its bytes: one that differs is a
/// difference, and the copy's own is never replaced without --force.
#[test]
fn copy_refresh_paths_sees_references_and_joints_to_outside_the_unit() {
    let l = landed_shelf_with("refresh-paths-side", SHARED_FEATURES, REFRESH_COPY);
    for p in [&l.copy, &l.shared] {
        add_loose(p, [1, 1, 1]);
        let mut p = p.lock().unwrap();
        let gens = p.at("ReplicatedStorage.Generators");
        for name in ["Oak", "Elm"] {
            p.dom.insert(gens, InstanceBuilder::new("ModuleScript").with_name(name));
        }
    }
    let point = |p: &Mutex<Place>, to: &str| {
        let mut p = p.lock().unwrap();
        let to = p.at(&format!("ReplicatedStorage.Generators.{to}"));
        p.set("Workspace.Shelf", "Generator", Variant::Ref(to));
    };
    let generator = || {
        let p = l.copy.lock().unwrap();
        let r = ref_prop(&p, "Workspace.Shelf", "Generator");
        path_of(&p.dom, r)
    };
    let run = |args: &[&str], want: (i32, &str)| {
        let (code, v, _) = l.refresh(&[&["--paths", "shelf"], args].concat());
        assert_eq!((code, units(&v)[0]["state"].as_str()), (want.0, Some(want.1)), "{v}");
        v
    };
    let bytes = |p: &Mutex<Place>| p.lock().unwrap().unit_bytes("shelf");
    point(&l.shared, "Oak");
    assert_eq!(bytes(&l.copy), bytes(&l.shared), "the bytes can't tell");
    run(&[], (0, "refreshed"));
    assert_eq!(generator(), "ReplicatedStorage.Generators.Oak");
    run(&[], (0, "unchanged"));
    // a weld from the sign to something outside
    {
        let mut p = l.shared.lock().unwrap();
        let (sign, loose) = (p.at("Workspace.Shelf.Sign"), p.at("Workspace.Loose"));
        p.dom.insert(sign, InstanceBuilder::new("Weld").with_name("ToLoose").with_property("Part0", sign).with_property("Part1", loose));
    }
    assert_eq!(bytes(&l.copy), bytes(&l.shared), "the bytes can't tell");
    run(&[], (0, "refreshed"));
    assert_eq!(children_named(&l.copy, "Workspace.Shelf.Sign", "ToLoose").len(), 1);
    run(&[], (0, "unchanged"));
    // re-pointed in the copy too, and never pulled
    point(&l.copy, "Elm");
    let v = run(&[], (2, "refused"));
    assert!(units(&v)[0]["changes"].to_string().contains("Generators.Oak -> ReplicatedStorage.Generators.Elm") && units(&v)[0]["error"].as_str().unwrap().contains("--force"), "{v}");
    assert_eq!(generator(), "ReplicatedStorage.Generators.Elm", "the copy's own reference was replaced");
    run(&["--force"], (0, "refreshed"));
    assert_eq!(generator(), "ReplicatedStorage.Generators.Oak");
    // the recorded target isn't in the copy: it can't hold more than it does; nor in either place
    let lose = |p: &Mutex<Place>| {
        let mut p = p.lock().unwrap();
        let shelf = p.at("ReplicatedStorage.Generators.Shelf");
        p.dom.destroy(shelf);
        p.set("Workspace.Shelf", "Generator", Variant::Ref(Ref::none()));
    };
    point(&l.shared, "Shelf");
    lose(&l.copy);
    run(&[], (0, "unchanged"));
    lose(&l.shared);
    run(&[], (0, "unchanged"));
}

#[test]
fn copy_refresh_paths_swaps_a_subtree_unstamped_and_never_deletes() {
    let l = landed_shelf_with("refresh-paths-subtree", SHARED_FEATURES, REFRESH_COPY);
    {
        let mut p = l.shared.lock().unwrap();
        let gens = p.at("ReplicatedStorage.Generators");
        p.dom.insert(gens, InstanceBuilder::new("ModuleScript").with_name("Extra"));
    }
    add_loose(&l.shared, [2, 2, 2]);
    let shelf = l.copy.lock().unwrap().unit_bytes("shelf");
    // a subtree that isn't a unit, and one only the shared place has (inserted)
    let (code, v, text) = l.refresh(&["--paths", "ReplicatedStorage.Generators,Workspace.Loose"]);
    assert_eq!(code, 0, "{v} {text}");
    assert!(units(&v).iter().all(|u| u["state"] == "refreshed" && u["unit"] == false), "{v}");
    assert!(resolve_path(&l.copy.lock().unwrap().dom, "ReplicatedStorage.Generators.Extra").is_some());
    assert!(resolve_path(&l.copy.lock().unwrap().dom, "Workspace.Loose").is_some());
    // never stamped under its key; the shelf's reference into the swapped folder points again
    assert!(l.copy.lock().unwrap().stamps.keys().all(|k| k == "shelf"), "{:?}", l.copy.lock().unwrap().stamps);
    let p = l.copy.lock().unwrap();
    assert_eq!(ref_prop(&p, "Workspace.Shelf", "Generator"), p.at("ReplicatedStorage.Generators.Shelf"), "the shelf's Generator wasn't pointed at the new module");
    assert_eq!(serialize(&p.dom, p.unit_root("shelf")[0]), shelf);
    drop(p);
    // not in the shared place: left in the copy
    {
        let mut p = l.copy.lock().unwrap();
        let ws = p.at("Workspace");
        p.dom.insert(ws, part("Mine", [0.0, 0.0, 9.0], [3, 3, 3]));
    }
    let (code, v, _) = l.refresh(&["--paths", "Workspace.Mine"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("missing")), "{v}");
    assert!(resolve_path(&l.copy.lock().unwrap().dom, "Workspace.Mine").is_some(), "a refresh deleted from the copy");
    // inside a unit, and project code: refused before anything runs
    let (code, v, _) = l.refresh(&["--paths", "Workspace.Shelf.Sign"]);
    assert!(code == 2 && v["error"].as_str().unwrap().contains("inside unit shelf"), "{v}");
    let (code, v, _) = l.refresh(&["--paths", "ReplicatedStorage.TS"]);
    assert!(code == 2 && v["error"].as_str().unwrap().contains("delivers code"), "{v}");
}

#[test]
fn copy_refresh_paths_refuses_an_older_copy_plugin_and_no_shared_studio() {
    // the copy's plugin lacks refreshPaths: refused before the shared place is read
    let l = landed_shelf("refresh-paths-old-plugin", SHARED_FEATURES);
    let (code, v, _) = l.refresh(&["--paths", "shelf"]);
    assert!(code == 1 && v["error"].as_str().unwrap().contains("gate plugin install"), "{v}");
    drop(l);
    // no shared Studio connected: refused with words, the copy left as it is
    let home = temp_home("refresh-paths-no-shared");
    let (repo, r, copy, _pa) = owned_shelf_with(&home, REFRESH_COPY);
    let before = copy.lock().unwrap().unit_bytes("shelf");
    let (code, v, _) = cli(&r, &repo, &["copy", "refresh", "a", "--paths", "shelf"]);
    let e = v["error"].as_str().unwrap_or("");
    assert!(code == 1 && e.contains("can't read place 1 live") && e.contains("no cloud fallback"), "{v}");
    assert_eq!(copy.lock().unwrap().unit_bytes("shelf"), before);
}

/// `cargo build --example gate-fake-view` puts it in target/<profile>/examples.
fn fake_view() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let profile = exe.parent().unwrap().parent().unwrap();
    let fake = profile.join("examples").join(format!("gate-fake-view{}", std::env::consts::EXE_SUFFIX));
    assert!(fake.is_file(), "{} is missing: run `cargo build --example gate-fake-view` first", fake.display());
    fake
}

/// Every byte of the fake place and its stamps.
fn snapshot(place: &Mutex<Place>) -> (Vec<u8>, BTreeMap<String, String>) {
    let p = place.lock().unwrap();
    let kids = p.dom.get_by_ref(p.dom.root_ref()).unwrap().children().to_vec();
    let mut out = vec![];
    rbx_binary::to_writer(&mut out, &p.dom, &kids).unwrap();
    (out, p.stamps.clone())
}

#[test]
fn view_copy_reads_a_subtree_outside_every_unit_and_writes_nothing() {
    let home = temp_home("viewcopy");
    let (wt, project) = worktree(&home, "wt");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "mine", Some(&wt));
    register(&c, "old", None);
    let r = start(&home, &project);
    // built in the copy outside every unit: the worktree declares none
    let place = Arc::new(Mutex::new(Place::new()));
    build_plinth(&mut place.lock().unwrap());
    let before = snapshot(&place);
    let _p = Plugin::run(&r.base, &connect(&r, "mine", &["test", "world", "copyRead"]), place.clone());
    let fake = fake_view().display().to_string();
    let mark = home.join("mark.jsonl");
    let mark_s = mark.display().to_string();
    let tmp = home.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    let tmp_s = tmp.display().to_string();
    let env = [("GATE_VIEW_EXE", fake.as_str()), ("GATE_FAKE_VIEW_MARK", mark_s.as_str()), ("TMP", tmp_s.as_str()), ("TEMP", tmp_s.as_str()), ("TMPDIR", tmp_s.as_str())];

    let (code, v, err) = cli_env(&r, &wt, &["view", "--copy", "Workspace.Plinth", "--info"], &env);
    assert_eq!(code, 0, "{v} {err}");
    assert_eq!(v["fake"], true, "stdout is gate-view's one JSON object: {v}");
    let args = v["args"].as_array().unwrap();
    assert_eq!(args[1..], [json!("--info"), json!("--json")], "gate's own flags taken out, the rest unchanged: {v}");
    let file = PathBuf::from(args[0].as_str().unwrap());
    assert!(file.starts_with(&tmp) && file.extension().is_some_and(|e| e == "rbxm"), "{}", file.display());
    assert!(err.contains("read Workspace.Plinth from copy mine") && err.contains("nothing in the copy changed"), "{err}");
    // the file is the subtree as the plugin serialized it: no GateId, no GateUnit
    let bytes = std::fs::read(&file).unwrap();
    {
        let p = place.lock().unwrap();
        assert_eq!(bytes, serialize(&p.dom, resolve_path(&p.dom, "Workspace.Plinth").unwrap()));
    }
    let dom = rbx_binary::from_reader(bytes.as_slice()).unwrap();
    let top = dom.get_by_ref(dom.root_ref()).unwrap().children()[0];
    assert_eq!(dom.get_by_ref(top).unwrap().name, "Plinth");
    for x in subtree(&dom, top) {
        assert!(attr_str(&dom, x, "GateId").is_none() && attr_str(&dom, x, "GateUnit").is_none(), "no ids or marks in the file");
    }
    // the read wrote nothing to the copy
    assert!(snapshot(&place) == before, "the copy changed");
    assert!(!wt.join("world").exists(), "nothing in the worktree either");

    // nothing at the path: exit 1, gate-view never started
    let (code, v, _) = cli_env(&r, &wt, &["view", "--copy", "Workspace.Nope", "--info"], &env);
    assert_eq!(code, 1, "{v}");
    assert!(v["error"].as_str().unwrap().contains("has nothing at Workspace.Nope"), "{v}");
    // a copy whose plugin predates copyRead: refused with what to do
    let _old = Plugin::run(&r.base, &connect(&r, "old", &["test", "world"]), Arc::new(Mutex::new(Place::new())));
    let (code, v, _) = cli_env(&r, &wt, &["view", "--copy", "Workspace.Plinth", "--copy-id", "old", "--info"], &env);
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("can't read a subtree") && e.contains("gate plugin install"), "{v}");
    assert_eq!(std::fs::read_to_string(&mark).unwrap().lines().count(), 1, "gate-view ran only for the read that worked");

    // never the shared place, never a test place, even with a plugin that has the flag
    let attrs: Attrs = Arc::new(Mutex::new(BTreeMap::new()));
    let shared = Arc::new(Mutex::new(Place::new()));
    build_plinth(&mut shared.lock().unwrap());
    let shared_before = snapshot(&shared);
    let _s = Plugin::shared(&r.base, &connect_place_with(&r, &attrs, "PC-A", &["test", "world", "worldLand", "copyRead"]), shared.clone(), attrs.clone());
    for (bad, want) in [
        (json!({"place": 1, "path": "Workspace.Plinth"}), 400),
        (json!({"place": 1, "shared": true, "path": "Workspace.Plinth"}), 400),
        (json!({"copy": "mine", "place": 1, "path": "Workspace.Plinth"}), 400),
        (json!({"path": "Workspace.Plinth"}), 400),
        (json!({"copy": "mine", "path": "Workspace..Plinth"}), 400),
        (json!({"copy": "test-3", "path": "Workspace.Plinth"}), 409),
    ] {
        let (code, v) = post(&r.base, "/gate/world/subtree", bad.clone());
        assert_eq!(code, want, "{bad}: {v}");
    }
    let (_, v) = post(&r.base, "/gate/world/subtree", json!({"place": 1, "path": "Workspace.Plinth"}));
    assert!(v["error"].as_str().unwrap().contains("never the shared place"), "{v}");
    assert!(snapshot(&shared) == shared_before, "the shared place changed");
}

/// A picture of copy-made content is taken all the same, with a warning naming what comes out
/// empty (on stderr: stdout stays gate-view's one JSON object).
#[test]
fn view_copy_warns_of_content_that_isnt_uploaded() {
    let home = temp_home("viewcopy-made");
    let (wt, project) = worktree(&home, "wt");
    register(&Copies::new(&home.join(".gate")), "mine", Some(&wt));
    let r = start(&home, &project);
    let place = Arc::new(Mutex::new(Place::new()));
    let roof = build_hut(&mut place.lock().unwrap(), None);
    let _p = Plugin::run(&r.base, &connect(&r, "mine", &["test", "world", "copyRead"]), place.clone());
    let fake = fake_view().display().to_string();
    let tmp_s = home.display().to_string();
    let env = [("GATE_VIEW_EXE", fake.as_str()), ("TMP", tmp_s.as_str()), ("TEMP", tmp_s.as_str()), ("TMPDIR", tmp_s.as_str())];
    let view = || cli_env(&r, &wt, &["view", "--copy", "Workspace.Hut", "--info"], &env);
    let (code, v, err) = view();
    assert!(code == 0 && !err.contains("WARNING"), "{v} {err}");
    place.lock().unwrap().editable.insert(roof, "MeshContent".into());
    let (code, v, err) = view();
    assert_eq!((code, v["fake"].as_bool()), (0, Some(true)), "{v} {err}");
    assert!(err.contains("WARNING") && err.contains("Object MeshContent at Hut.Roof") && err.contains("shows them empty"), "{err}");
}

// ---------------------------------------------------------------------------------------------
// gate world assets and the land's assets checks (W9-assets route A)

/// Workspace.Hut: a MeshPart `Roof` (MeshContent None) and a MeshPart `Door` with a Creator
/// Store mesh (`door_asset`, when given).
fn build_hut(p: &mut Place, door_asset: Option<u64>) -> Ref {
    use rbx_dom_weak::types::Content;
    let ws = p.at("Workspace");
    let hut = p.dom.insert(ws, InstanceBuilder::new("Model").with_name("Hut"));
    let roof = p.dom.insert(hut, InstanceBuilder::new("MeshPart").with_name("Roof").with_property("Anchored", true).with_property("MeshContent", Content::none()));
    let door = door_asset.map_or_else(Content::none, |a| Content::from_uri(format!("rbxassetid://{a}")));
    p.dom.insert(hut, InstanceBuilder::new("MeshPart").with_name("Door").with_property("Anchored", true).with_property("MeshContent", door));
    roof
}

/// The hut built in a copy, added as an owned unit and committed to main.
fn owned_hut(home: &Path, door_asset: Option<u64>) -> (PathBuf, Running, Arc<Mutex<Place>>, Plugin, Ref) {
    let (repo, project) = land_repo(home, "repo");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let r = start(home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    let roof = build_hut(&mut copy.lock().unwrap(), door_asset);
    let pa = Plugin::run(&r.base, &connect(&r, "a", &["world", "assets"]), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Hut", "--owned"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "hut"]);
    (repo, r, copy, pa, roof)
}

#[test]
fn world_assets_uploads_and_writes_assets_json() {
    let home = temp_home("assets");
    let (repo, project) = land_repo(&home, "repo");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let r = start(&home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    // the agent builds the roof from an EditableMesh: Studio would serialize it as None
    let roof = build_hut(&mut copy.lock().unwrap(), None);
    copy.lock().unwrap().editable.insert(roof, "MeshContent".into());
    let _pa = Plugin::run(&r.base, &connect(&r, "a", &["world", "assets"]), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Hut", "--owned"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("refused")), "a pull can't keep copy-made meshes: {v}");
    let e = units(&v)[0]["error"].as_str().unwrap();
    assert!(e.starts_with("unit hut is declared, but nothing was pulled") && e.contains("Object MeshContent at Hut.Roof") && e.contains("gate world assets hut next") && !e.contains("nothing was written"), "{e}");
    assert!(!v["warnings"].to_string().contains("declared"), "said once: {v}");
    assert!(std::fs::read_to_string(repo.join("world/units.json")).unwrap().contains(r#""id":"hut""#), "declared, so gate world assets can take it");
    assert!(std::fs::read_to_string(repo.join(".gitattributes")).unwrap_or_default().contains("world/**/*.rbxm"), "git is set up as by any add");
    // a pull of it did write nothing, and says so
    let (code, p, _) = cli(&r, &repo, &["world", "pull", "hut"]);
    let e = units(&p)[0]["error"].as_str().unwrap();
    assert!(code == 2 && e.contains("gate world assets hut first") && e.ends_with("nothing was written"), "{p}");
    assert!(!repo.join("world/units/hut.rbxm").exists() && !repo.join("world/assets.json").exists());

    // no creator anywhere: the project names one (the copy can't tell the owner)
    let text = std::fs::read_to_string(&project).unwrap().replace(r#""gate":{"world":"world"}"#, r#""gate":{"world":"world","assetCreator":{"group":5}}"#);
    std::fs::write(&project, text).unwrap();
    let (code, v, _) = cli(&r, &repo, &["world", "assets"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!((v["creator"].clone(), v["creatorFrom"].as_str(), v["recorded"].as_u64()), (json!({"group": 5}), Some("project"), Some(1)), "{v}");
    let up = &units(&v)[0]["uploads"][0];
    assert_eq!((up["path"].as_str(), up["assetId"].as_u64(), up["how"].as_str()), (Some("Hut.Roof"), Some(900_001), Some("ApplyMesh")), "{v}");
    assert_eq!(copy.lock().unwrap().asset_calls, vec![json!({"path": "Hut.Roof", "property": "MeshContent", "creator": {"type": "Group", "id": 5}})]);
    assert_eq!(v["pulled"][0]["state"], "pulled", "{v}");

    // assets.json: the unit, the roof's GateId, the asset, the group and the source
    let file: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("world/assets.json")).unwrap()).unwrap();
    let a = &file["assets"][0];
    let gid = gid_of(&copy.lock().unwrap().dom, roof).expect("the roof has a GateId");
    assert_eq!(
        (a["unit"].as_str(), a["gid"].as_str(), a["path"].as_str(), a["property"].as_str(), a["type"].as_str(), a["assetId"].as_u64(), a["creator"].clone(), a["source"].as_str()),
        (Some("hut"), Some(gid.as_str()), Some("Hut.Roof"), Some("MeshContent"), Some("Mesh"), Some(900_001), json!({"group": 5}), Some("fnv-Hut.Roof")),
        "{file}"
    );
    // the unit's file now loads the asset: an asset id, and nothing copy-made left
    let t = gate::world::tree::Tree::read(&std::fs::read(repo.join("world/units/hut.rbxm")).unwrap()).unwrap();
    assert!(t.asset_ids().contains(&900_001) && t.local_content.is_empty(), "{:?}", t.asset_ids());
    let roof_node = t.nodes.iter().find(|n| n.name == "Roof").unwrap();
    assert_eq!(roof_node.gid.as_deref(), Some(gid.as_str()), "the same roof instance");
    // nothing left to upload: a second run uploads nothing
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("nothing")), "{v}");
    assert_eq!(copy.lock().unwrap().asset_calls.len(), 1);
}

/// An upload can't be undone, so `--dry-run` says first what would go up and as whom, and
/// nothing is uploaded, swapped, stamped or written.
#[test]
fn world_assets_dry_run_lists_uploads_and_writes_nothing() {
    let home = temp_home("assets-dry");
    let (repo, r, copy, _pa) = many_meshes_hut(&home, 2);
    copy.lock().unwrap().fail_swaps.insert("Hut.M1".into());
    let (roof_gid, m1) = {
        let p = copy.lock().unwrap();
        (gid_of(&p.dom, p.at("Workspace.Hut.Roof")), p.at("Workspace.Hut.M1"))
    };
    let before = git(&repo, &["status", "--porcelain", "-uall"]);
    let (dom, stamps) = {
        let p = copy.lock().unwrap();
        (serialize(&p.dom, p.at("Workspace.Hut")), p.stamps.clone())
    };
    let dry = |args: &[&str]| cli(&r, &repo, &[&["world", "assets", "--dry-run"], args].concat());
    let (code, v, _) = dry(&["hut"]);
    assert_eq!((code, v["dryRun"].as_bool(), v["creator"].clone(), v["creatorFrom"].as_str(), v["wouldUpload"].as_u64()), (0, Some(true), json!({"group": 5}), Some("project"), Some(3)), "{v}");
    assert_eq!(units(&v)[0]["state"], "planned", "{v}");
    assert_eq!(units(&v)[0]["uploads"][0], json!({"path": "Hut.Roof", "gid": roof_gid.unwrap(), "class": "MeshPart", "property": "MeshContent", "type": "Mesh", "kind": "Object"}), "{v}");
    // the flag wins here too
    let (code, v, _) = dry(&["--user", "8"]);
    assert_eq!((code, v["creator"].clone(), v["creatorFrom"].as_str()), (0, json!({"user": 8}), Some("flag")), "{v}");
    {
        let p = copy.lock().unwrap();
        assert!(p.asset_calls.is_empty() && p.asset_jobs.is_empty(), "nothing was uploaded");
        assert_eq!((serialize(&p.dom, p.at("Workspace.Hut")), p.stamps.clone()), (dom, stamps), "the copy is as it was");
    }
    assert_eq!(git(&repo, &["status", "--porcelain", "-uall"]), before, "nothing was written");
    // an upload whose swap failed is swapped in again, not uploaded twice; then nothing is left
    assert_eq!(cli(&r, &repo, &["world", "assets", "hut"]).0, 2);
    let (code, v, _) = dry(&["hut"]);
    let ups = units(&v)[0]["uploads"].as_array().unwrap();
    assert_eq!((code, v["wouldUpload"].as_u64(), ups.len(), ups[0]["path"].as_str(), ups[0]["assetId"].is_u64()), (0, Some(0), 1, Some("Hut.M1"), true), "{v}");
    // renamed since: still that upload, told by its GateId, and another part now at its old path isn't
    let rename = |x: Ref, name: &str| copy.lock().unwrap().dom.get_by_ref_mut(x).unwrap().name = name.into();
    rename(m1, "Wall");
    let other = {
        let mut p = copy.lock().unwrap();
        let hut = p.at("Workspace.Hut");
        let gid = Attributes::new().with("GateId", Variant::String("other".into()));
        let m = p.dom.insert(hut, InstanceBuilder::new("MeshPart").with_name("M1").with_property("Attributes", gid));
        p.editable.insert(m, "MeshContent".into());
        m
    };
    let (_, v, _) = dry(&["hut"]);
    let got: Vec<_> = units(&v)[0]["uploads"].as_array().unwrap().iter().map(|x| (x["path"].as_str().unwrap(), x["assetId"].is_u64())).collect();
    assert_eq!((v["wouldUpload"].as_u64(), got), (Some(1), vec![("Hut.Wall", true), ("Hut.M1", false)]), "{v}");
    copy.lock().unwrap().dom.destroy(other);
    copy.lock().unwrap().editable.remove(&other);
    rename(m1, "M1");
    copy.lock().unwrap().fail_swaps.clear();
    assert_eq!(cli(&r, &repo, &["world", "assets", "hut"]).0, 0);
    let (code, v, _) = dry(&["hut"]);
    assert_eq!((code, units(&v)[0]["state"].as_str(), v["wouldUpload"].as_u64()), (0, Some("nothing"), Some(0)), "{v}");
    // a unit the copy lacks: exit 2, as the upload would
    {
        let mut p = copy.lock().unwrap();
        let hut = p.at("Workspace.Hut");
        p.dom.destroy(hut);
    }
    let (code, v, _) = dry(&["hut"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("missing")), "{v}");
}

/// A job that fails partway (Studio reconnected during the second job of a unit) keeps the
/// first job's asset ids in assets.json and exits 1; the rerun uploads only the rest.
#[test]
fn world_assets_keeps_earlier_jobs_when_a_later_job_fails() {
    let home = temp_home("assets-partial");
    let (repo, r, copy, _pa) = many_meshes_hut(&home, 44);
    copy.lock().unwrap().lose_assets_job = Some((2, "a".into()));
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, units(&v)[0]["state"].as_str(), v["recorded"].as_u64()), (1, Some("failed"), Some(40)), "{v}");
    assert!(units(&v)[0]["error"].as_str().unwrap().contains("reconnected"), "{v}");
    assert!(v["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("a job failed")), "{v}");
    let file: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("world/assets.json")).unwrap()).unwrap();
    assert_eq!(file["assets"].as_array().unwrap().len(), 40, "the first job's uploads are recorded: {file}");
    let jobs = copy.lock().unwrap().asset_jobs.clone();
    assert!(jobs.iter().all(|j| j[0]["known"] == json!([])), "swapped uploads are never offered again: {jobs:?}");
    // the rerun uploads only the five left, then pulls the unit and fills in the GateIds
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, units(&v)[0]["state"].as_str(), v["recorded"].as_u64()), (0, Some("uploaded"), Some(5)), "{v}");
    assert_eq!(v["pulled"][0]["state"], "pulled", "{v}");
    assert_eq!(copy.lock().unwrap().asset_calls.len(), 45);
    let file: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("world/assets.json")).unwrap()).unwrap();
    let list = file["assets"].as_array().unwrap();
    assert!(list.len() == 45 && list.iter().all(|a| a["gid"].is_string()), "{file}");
}

/// The hut with `n` more copy-made MeshParts `M0..` beside the roof, declared (not pulled), in
/// copy "a" with the group 5 as assetCreator.
fn many_meshes_hut(home: &Path, n: usize) -> (PathBuf, Running, Arc<Mutex<Place>>, Plugin) {
    many_meshes_hut_named(home, n, |i| format!("M{i}"))
}

fn many_meshes_hut_named(home: &Path, n: usize, name: impl Fn(usize) -> String) -> (PathBuf, Running, Arc<Mutex<Place>>, Plugin) {
    use rbx_dom_weak::types::Content;
    let (repo, project) = land_repo(home, "repo");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let text = std::fs::read_to_string(&project).unwrap().replace(r#""gate":{"world":"world"}"#, r#""gate":{"world":"world","assetCreator":{"group":5}}"#);
    std::fs::write(&project, text).unwrap();
    let r = start(home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = copy.lock().unwrap();
        let roof = build_hut(&mut p, None);
        p.editable.insert(roof, "MeshContent".into());
        let hut = p.dom.get_by_ref(roof).unwrap().parent();
        for i in 0..n {
            let m = p.dom.insert(hut, InstanceBuilder::new("MeshPart").with_name(name(i)).with_property("Anchored", true).with_property("MeshContent", Content::none()));
            p.editable.insert(m, "MeshContent".into());
        }
    }
    let pa = Plugin::run(&r.base, &connect(&r, "a", &["world", "assets"]), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Hut", "--owned"]);
    assert_eq!(code, 2, "declared, not pulled: {v}");
    (repo, r, copy, pa)
}

/// What failed in a run isn't tried again in it (`skip`), an upload whose swap failed is
/// recorded `unswapped` and swapped in again by the next run without a second upload (`known`),
/// and a unit whose uploads all failed reads `failed` with exit 2.
#[test]
fn world_assets_skips_failures_and_swaps_recorded_ids_in_again() {
    let home = temp_home("assets-skip");
    let (repo, r, copy, _pa) = many_meshes_hut(&home, 44);
    {
        let mut p = copy.lock().unwrap();
        p.fail_uploads.insert("Hut.M0".into());
        p.fail_swaps.insert("Hut.M1".into());
    }
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, units(&v)[0]["state"].as_str(), v["recorded"].as_u64()), (2, Some("uploaded"), Some(44)), "{v}");
    let ups = units(&v)[0]["uploads"].as_array().unwrap().clone();
    assert_eq!((ups.iter().filter(|x| x["path"] == "Hut.M0").count(), ups.iter().filter(|x| x["path"] == "Hut.M1").count()), (1, 1), "tried once each: {v}");
    let jobs = copy.lock().unwrap().asset_jobs.clone();
    assert_eq!(jobs.len(), 2, "{jobs:?}");
    assert_eq!(jobs[1][0]["skip"], json!([{"path": "Hut.M0", "property": "MeshContent"}, {"path": "Hut.M1", "property": "MeshContent"}]), "{jobs:?}");
    assert_eq!(copy.lock().unwrap().asset_calls.len(), 45);
    let file: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("world/assets.json")).unwrap()).unwrap();
    let m1 = file["assets"].as_array().unwrap().iter().find(|a| a["path"] == "Hut.M1").cloned().unwrap();
    assert_eq!(m1["unswapped"], true, "{file}");
    assert!(file["assets"].as_array().unwrap().iter().filter(|a| a["path"] != "Hut.M1").all(|a| a["unswapped"].is_null()), "{file}");

    // the next run: M1's recorded id is offered and swapped in without an upload; M0 is tried again
    copy.lock().unwrap().fail_swaps.clear();
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, units(&v)[0]["state"].as_str(), v["recorded"].as_u64()), (2, Some("uploaded"), Some(0)), "{v}");
    let jobs = copy.lock().unwrap().asset_jobs.clone();
    assert_eq!(jobs[2][0]["known"].as_array().unwrap().iter().map(|k| k["path"].clone()).collect::<Vec<_>>(), vec![json!("Hut.M1")], "only the unswapped upload is offered: {jobs:?}");
    let m1 = units(&v)[0]["uploads"].as_array().unwrap().iter().find(|x| x["path"] == "Hut.M1").cloned().unwrap();
    assert_eq!((m1["reused"].clone(), m1["swapped"].clone(), m1["assetId"].clone()), (json!(true), json!(true), json!(900_003)), "{v}");
    assert_eq!(copy.lock().unwrap().asset_calls.len(), 46, "only M0 tried again");
    let file: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("world/assets.json")).unwrap()).unwrap();
    assert!(file["assets"].as_array().unwrap().iter().all(|a| a["unswapped"].is_null()), "{file}");

    // only M0 is left and its upload fails: the unit failed, exit 2 (not "nothing")
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (2, Some("failed")), "{v}");
    assert!(units(&v)[0]["uploads"][0]["error"].as_str().unwrap().contains("not authorized"), "{v}");
}

/// Same-named meshes each keep their own entry (and their own GateId after the pull), and one
/// whose upload failed doesn't hide its siblings.
#[test]
fn world_assets_tells_same_named_meshes_apart() {
    let home = temp_home("assets-twins");
    let (repo, r, copy, _pa) = many_meshes_hut_named(&home, 3, |_| "Rock".into());
    copy.lock().unwrap().fail_swaps.insert("Hut.Rock".into());
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, v["recorded"].as_u64()), (2, Some(4)), "{v}");
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!(code, 2, "{v}");
    copy.lock().unwrap().fail_swaps.clear();
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, v["recorded"].as_u64()), (0, Some(0)), "{v}");
    let file: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("world/assets.json")).unwrap()).unwrap();
    let list = file["assets"].as_array().unwrap();
    let col = |k: &str| list.iter().map(|a| a[k].to_string()).collect::<BTreeSet<_>>().len();
    assert_eq!((list.len(), col("assetId"), col("gid"), col("path")), (4, 4, 4, 4), "{file}");
    assert!(list.iter().all(|a| a["gid"].is_string() && a["unswapped"].is_null()), "{file}");
    assert_eq!(copy.lock().unwrap().asset_calls.len(), 4, "nothing uploaded twice");
}

/// A pull refused after the uploads (one failed) leaves the unit's old file, where the copy's
/// paths name other instances: no entry takes a GateId from it, and none loses its own.
#[test]
fn world_assets_fills_gate_ids_only_from_a_file_the_pull_wrote() {
    use rbx_dom_weak::types::Content;
    let home = temp_home("assets-stale");
    let (repo, r, copy, _pa) = many_meshes_hut_named(&home, 2, |_| "Rock".into());
    let entries = || -> Vec<Value> {
        let file: Value = serde_json::from_str(&std::fs::read_to_string(repo.join("world/assets.json")).unwrap()).unwrap();
        file["assets"].as_array().unwrap().clone()
    };
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, v["pulled"][0]["state"].as_str()), (0, Some("pulled")), "{v}");
    let second = entries().into_iter().find(|a| a["path"] == "Hut.Rock[2]").unwrap();
    assert!(second["gid"].is_string(), "{second}");
    // the first rock goes, a new one comes last (so it is Rock[2] now), and another mesh fails
    {
        let mut p = copy.lock().unwrap();
        let hut = p.at("Workspace.Hut");
        let first = p.dom.get_by_ref(hut).unwrap().children().iter().copied().find(|c| p.dom.get_by_ref(*c).unwrap().name == "Rock").unwrap();
        p.dom.destroy(first);
        for name in ["Rock", "Bad"] {
            let m = p.dom.insert(hut, InstanceBuilder::new("MeshPart").with_name(name).with_property("Anchored", true).with_property("MeshContent", Content::none()));
            p.editable.insert(m, "MeshContent".into());
        }
        p.fail_uploads.insert("Hut.Bad".into());
    }
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, v["pulled"][0]["state"].as_str()), (2, Some("refused")), "{v}");
    let list = entries();
    assert!(list.contains(&second), "the second rock's entry is gone: {list:?}");
    assert!(list.iter().any(|a| a["path"] == "Hut.Rock[2]" && a["gid"].is_null()), "the new rock has another's GateId: {list:?}");
    // the rest uploaded and pulled: each its own
    copy.lock().unwrap().fail_uploads.clear();
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!((code, v["pulled"][0]["state"].as_str()), (0, Some("pulled")), "{v}");
    let list = entries();
    assert!(list.contains(&second) && list.iter().all(|a| a["gid"].is_string()), "{list:?}");
    assert_eq!(list.iter().map(|a| a["gid"].to_string()).collect::<BTreeSet<_>>().len(), list.len(), "{list:?}");
}

/// A copy whose plugin can't upload: the first job's refusal is the command's error (exit 1),
/// not a unit list.
#[test]
fn world_assets_refuses_an_older_plugin_with_words() {
    let home = temp_home("assets-old");
    let (repo, project) = land_repo(&home, "repo");
    let c = Copies::new(&home.join(".gate"));
    register(&c, "a", Some(&repo));
    let text = std::fs::read_to_string(&project).unwrap().replace(r#""gate":{"world":"world"}"#, r#""gate":{"world":"world","assetCreator":{"group":5}}"#);
    std::fs::write(&project, text).unwrap();
    let r = start(&home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    build_hut(&mut copy.lock().unwrap(), None);
    let _pa = Plugin::run(&r.base, &connect(&r, "a", &["world"]), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Hut", "--owned"]);
    assert_eq!(code, 0, "{v}");
    let (code, v, _) = cli(&r, &repo, &["world", "assets", "hut"]);
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap_or_default();
    assert!(e.contains("older than this gate and can't upload meshes or images") && v["units"].is_null(), "{v}");
}

/// main's hut file with the roof's MeshContent made Opaque (a CreateDataModelContentAsync handle
/// as Studio would write it), committed.
fn commit_opaque_roof(repo: &Path) {
    let f = repo.join("world/units/hut.rbxm");
    let b = std::fs::read(&f).unwrap();
    let c = gate::world::rbxm::read(&b).unwrap();
    let opaque = (0..2).map(|i| c.with_content_kind_for_tests("MeshPart", "MeshContent", i, 3)).find(|x| gate::world::rbxm::read(x).unwrap().local_content().unwrap().iter().any(|l| l.path == "Hut.Roof")).unwrap();
    std::fs::write(&f, opaque).unwrap();
    git(repo, &["commit", "-qam", "opaque roof"]);
}

fn shared_place(r: &Running) -> (Arc<Mutex<Place>>, Attrs, Plugin) {
    let shared = Arc::new(Mutex::new(Place::new()));
    let attrs: Attrs = Arc::default();
    let ps = Plugin::shared(&r.base, &connect_place(r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    (shared, attrs, ps)
}

#[test]
fn world_land_refuses_unuploaded_mesh_content() {
    let home = temp_home("assets-refuse");
    let (repo, r, _copy, _pa, _roof) = owned_hut(&home, None);
    commit_opaque_roof(&repo);
    let (shared, _attrs, _ps) = shared_place(&r);
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (2, Some("refused")), "{v}");
    let e = world_units(&v)[0]["error"].as_str().unwrap();
    assert!(e.contains("unit hut holds content that isn't uploaded (Opaque MeshContent at Hut.Roof)") && e.contains("gate world assets hut") && e.contains("--force"), "{e}");
    assert_eq!(world_units(&v)[0]["localContent"][0]["kind"], "Opaque", "{v}");
    assert!(shared.lock().unwrap().unit_root("hut").is_empty(), "a refused land wrote the unit");
    assert!(v["error"].as_str().unwrap().contains("nothing written (code included)"), "{v}");
}

#[test]
fn world_land_force_lands_unuploaded_with_warning() {
    let home = temp_home("assets-force");
    let (repo, r, _copy, _pa, _roof) = owned_hut(&home, None);
    commit_opaque_roof(&repo);
    let (shared, _attrs, _ps) = shared_place(&r);
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init", "--force"]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("inserted")), "{v}");
    let w = v["warnings"].to_string();
    assert!(w.contains("hut: --force lands content that isn't uploaded (Opaque MeshContent at Hut.Roof)"), "{v}");
    assert_eq!(shared.lock().unwrap().unit_root("hut").len(), 1, "the forced land didn't write the unit");
}

#[test]
fn world_land_warns_unknown_asset_id() {
    let home = temp_home("assets-unknown");
    let (repo, r, _copy, _pa, _roof) = owned_hut(&home, Some(4242));
    let (shared, _attrs, _ps) = shared_place(&r);
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init", "--dry-run"]);
    assert_eq!((code, world_units(&v)[0]["action"].as_str()), (0, Some("insert")), "{v}");
    assert!(v["warnings"].to_string().contains("hut: new asset ids: 4242 (in neither the shared place's unit, the last land's file nor world/assets.json)"), "{v}");
    assert!(shared.lock().unwrap().unit_root("hut").is_empty(), "a dry run wrote");
    // an id world/assets.json records (this repo uploaded it) is known
    std::fs::write(
        repo.join("world/assets.json"),
        r#"{"assets":[{"unit":"hut","path":"Hut.Door","property":"MeshContent","type":"Mesh","assetId":4242,"creator":{"group":5},"source":"x"}]}"#,
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "assets"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, world_units(&v)[0]["state"].as_str()), (0, Some("inserted")), "{v}");
    assert!(!v["warnings"].to_string().contains("new asset ids"), "{v}");
}

// ---------------------------------------------------------------------------------------------
// built units (design docs/design/built-units.md, B1): records at pull and add, the land check

/// Sets `gate.builds` in the project file at `top`, writes the builder files they name, commits.
fn declare_builds(top: &Path, builds: Value, builders: &[&str]) {
    let f = top.join("default.project.json");
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
    v["gate"]["builds"] = builds;
    std::fs::write(&f, v.to_string()).unwrap();
    for b in builders {
        let p = top.join(b);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "return function() end\n").unwrap();
    }
    git(top, &["add", "-A"]);
    git(top, &["commit", "-q", "-m", "builds"]);
}

fn stale(r: &Running, cwd: &Path) -> (i32, Value) {
    let (code, v, _) = cli(r, cwd, &["world", "stale"]);
    (code, v)
}

/// A worktree with the plinth declared and pulled, its build declared (builder
/// tools/Plinth.luau, inputs out/*.luau) and committed; no record yet.
fn built_plinth(home: &Path) -> (PathBuf, Running, Arc<Mutex<Place>>, Plugin) {
    let (wt, _project) = worktree(home, "wt");
    register(&Copies::new(&home.join(".gate")), "a", Some(&wt));
    let r = start(home, &wt.join("default.project.json"));
    let place = Arc::new(Mutex::new(Place::new()));
    build_plinth(&mut place.lock().unwrap());
    let p = Plugin::run(&r.base, &connect(&r, "a", &["world"]), place.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!(code, 0, "{v}");
    assert!(units(&v)[0].get("built").is_none(), "no build declared, no record: {v}");
    declare_builds(&wt, json!({"plinth": {"builder": "tools/Plinth.luau", "inputs": ["out/*.luau"]}}), &["tools/Plinth.luau"]);
    (wt, r, place, p)
}

#[test]
fn world_pull_named_writes_a_build_record_and_a_bare_pull_only_warns() {
    let home = temp_home("built-pull");
    let (wt, r, place, _p) = built_plinth(&home);
    let rec = wt.join("world/units/plinth.built.json");
    assert_eq!(stale(&r, &wt).0, 2, "never built");
    // a bare pull writes the copy's edit but no record, and says which builds it skipped
    place.lock().unwrap().set("Workspace.Plinth.Base", "Anchored", Variant::Bool(false));
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!(code, 0, "{v}");
    assert!(!rec.exists() && units(&v)[0].get("built").is_none(), "{v}");
    assert!(v["warnings"].to_string().contains("records no builds") && v["warnings"].to_string().contains("plinth"), "{v}");
    // a named pull records every input's blob, HEAD and whether they were committed
    git(&wt, &["commit", "-qam", "pulled"]);
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "plinth"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(units(&v)[0]["built"], json!({"written": true, "inputs": 2, "dirty": false}), "{v}");
    let text = std::fs::read_to_string(&rec).unwrap();
    let head = git(&wt, &["rev-parse", "HEAD"]).trim().to_string();
    let blob = git(&wt, &["rev-parse", "HEAD:out/A.luau"]).trim().to_string();
    assert!(text.starts_with("{\n  \"version\": 1,\n  \"steps\": [\n    {\"builder\":\"tools/Plinth.luau\"}\n  ],\n  \"inputs\": {\n"), "{text}");
    assert!(text.contains(&format!("    \"out/A.luau\": \"{blob}\",\n")) && text.contains(&format!("\"commit\": \"{head}\"")) && text.ends_with("\"dirty\": false\n}\n"), "{text}");
    let (code, v) = stale(&r, &wt);
    assert_eq!((code, v["counts"]["fresh"].as_u64()), (0, Some(1)), "{v}");
    // the record is marked -merge for git
    assert!(std::fs::read_to_string(wt.join(".gitattributes")).unwrap().contains("world/units/*.built.json -merge"));
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "record"]);
    // an input changes: stale, saying what and how to fix it
    std::fs::write(wt.join("out/A.luau"), "return 'b'\n").unwrap();
    let (code, v) = stale(&r, &wt);
    let u = &v["places"][0]["units"][0];
    assert_eq!((code, u["state"].as_str(), u["changed"][0]["path"].as_str()), (2, Some("stale"), Some("out/A.luau")), "{v}");
    assert_eq!(u["fix"], "rebuild plinth in your copy (run tools/Plinth.luau there), then gate world pull plinth", "{v}");
    // a bare pull never stamps it fresh
    let before = std::fs::read(&rec).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "pull"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(std::fs::read(&rec).unwrap(), before);
    assert_eq!(stale(&r, &wt).0, 2);
}

/// A stamped record (gate world stamp) is replaced by a real one when the unit is pulled.
#[test]
fn world_pull_replaces_a_stamped_record_with_a_real_one() {
    let home = temp_home("built-stamp");
    let (wt, r, _place, _p) = built_plinth(&home);
    let rec = wt.join("world/units/plinth.built.json");
    let (code, v, _) = cli(&r, &wt, &["world", "stamp", "plinth"]);
    assert_eq!(code, 0, "{v}");
    assert!(std::fs::read_to_string(&rec).unwrap().ends_with("\"dirty\": false,\n  \"stamped\": true\n}\n"));
    let (code, v) = stale(&r, &wt);
    assert_eq!((code, v["places"][0]["units"][0]["stamped"].as_bool()), (0, Some(true)), "{v}");
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "stamp"]);
    let stamped: Value = serde_json::from_slice(&std::fs::read(&rec).unwrap()).unwrap();
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "plinth"]);
    assert_eq!((code, units(&v)[0]["built"]["written"].as_bool()), (0, Some(true)), "{v}");
    assert!(!std::fs::read_to_string(&rec).unwrap().contains("stamped"));
    // the spec's point: a stamp records what a real pull of the same inputs records
    let real: Value = serde_json::from_slice(&std::fs::read(&rec).unwrap()).unwrap();
    assert_eq!((&stamped["inputs"], &stamped["steps"]), (&real["inputs"], &real["steps"]), "stamped {stamped}, pulled {real}");
    assert!(stamped["inputs"].as_object().is_some_and(|o| !o.is_empty()), "{stamped}");
    let (code, v) = stale(&r, &wt);
    assert_eq!((code, v["stamped"].as_u64()), (0, Some(0)), "{v}");
    assert!(v["places"][0]["units"][0].get("stamped").is_none(), "{v}");
}

#[test]
fn world_pull_of_an_unchanged_rebuild_still_writes_its_record() {
    let home = temp_home("built-unchanged");
    let (wt, r, _place, _p) = built_plinth(&home);
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "plinth"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("unchanged")), "{v}");
    assert_eq!(units(&v)[0]["built"]["written"], true, "{v}");
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "record"]);
    // new inputs, the same output: the pull is `unchanged`, and the record takes the new inputs
    std::fs::write(wt.join("out/A.luau"), "return 'b'\n").unwrap();
    assert_eq!(stale(&r, &wt).0, 2);
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "plinth"]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("unchanged")), "{v}");
    assert_eq!(units(&v)[0]["built"], json!({"written": true, "inputs": 2, "dirty": true}), "uncommitted input: {v}");
    let (code, v) = stale(&r, &wt);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["places"][0]["units"][0]["dirty"], true, "{v}");
    // fresh, so the dirty record is right (D10): listed, never warned
    assert!(!v["warnings"].to_string().contains("uncommitted files"), "{v}");
    // stale again: now it warns that it was made from uncommitted files
    std::fs::write(wt.join("out/A.luau"), "return 'c'\n").unwrap();
    let (code, v) = stale(&r, &wt);
    assert_eq!(code, 2, "{v}");
    assert!(v["warnings"].to_string().contains("uncommitted files"), "{v}");
}

#[test]
fn world_pull_refuses_a_bad_build_declaration_before_the_copy_job() {
    let home = temp_home("built-bad");
    let (wt, r, place, _p) = built_plinth(&home);
    declare_builds(&wt, json!({"plinth": {"builder": "tools/Gone.luau"}}), &[]);
    place.lock().unwrap().set("Workspace.Plinth.Base", "Anchored", Variant::Bool(false));
    let (code, v, _) = cli(&r, &wt, &["world", "pull", "plinth"]);
    assert_eq!(code, 1, "{v}");
    let e = v["error"].as_str().unwrap();
    assert!(e.contains("builder tools/Gone.luau") && e.contains("Nothing was pulled"), "{e}");
    assert_eq!(git(&wt, &["status", "--porcelain"]), "", "the copy's edit wasn't pulled: {v}");
    // a glob matching nothing, and both builder and steps, too
    for builds in [json!({"plinth": {"builder": "tools/Plinth.luau", "inputs": ["src/**"]}}), json!({"plinth": {"builder": "tools/Plinth.luau", "steps": [{"builder": "tools/Plinth.luau"}]}})] {
        declare_builds(&wt, builds, &["tools/Plinth.luau"]);
        let (code, v, _) = cli(&r, &wt, &["world", "pull", "plinth"]);
        assert_eq!(code, 1, "{v}");
        assert_eq!(git(&wt, &["status", "--porcelain"]), "", "{v}");
    }
}

#[test]
fn world_add_of_a_declared_build_writes_its_record() {
    let home = temp_home("built-add");
    let (wt, _project) = worktree(&home, "wt");
    register(&Copies::new(&home.join(".gate")), "a", Some(&wt));
    let r = start(&home, &wt.join("default.project.json"));
    let place = Arc::new(Mutex::new(Place::new()));
    build_plinth(&mut place.lock().unwrap());
    let _p = Plugin::run(&r.base, &connect(&r, "a", &["world"]), place.clone());
    // the build is declared first, then the unit added: the add records it
    declare_builds(&wt, json!({"plinth": {"builder": "tools/Plinth.luau"}}), &["tools/Plinth.luau"]);
    assert_eq!(stale(&r, &wt).1["places"][0]["undeclared"], json!(["plinth"]));
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(units(&v)[0]["built"], json!({"written": true, "inputs": 1, "dirty": false}), "{v}");
    assert!(wt.join("world/units/plinth.built.json").is_file());
    let (code, v) = stale(&r, &wt);
    assert_eq!((code, v["counts"]["fresh"].as_u64()), (0, Some(1)), "{v}");
}

/// A build whose inputs cover the world folder (`world/*.json`): the add records units.json as
/// the add leaves it, so the unit reads fresh as soon as the add ends.
#[test]
fn world_add_of_a_build_reading_the_world_folder_records_units_json_as_written() {
    let home = temp_home("built-add-world");
    let (wt, _project) = worktree(&home, "wt");
    register(&Copies::new(&home.join(".gate")), "a", Some(&wt));
    let r = start(&home, &wt.join("default.project.json"));
    let place = Arc::new(Mutex::new(Place::new()));
    build_plinth(&mut place.lock().unwrap());
    let _p = Plugin::run(&r.base, &connect(&r, "a", &["world"]), place.clone());
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Other", "--class", "Folder"]);
    assert_eq!(code, 0, "{v}");
    declare_builds(&wt, json!({"plinth": {"builder": "tools/Plinth.luau", "inputs": ["world/*.json"]}}), &["tools/Plinth.luau"]);
    let (code, v, _) = cli(&r, &wt, &["world", "add", "Workspace.Plinth"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(units(&v)[0]["built"], json!({"written": true, "inputs": 2, "dirty": true}), "{v}");
    let (code, v) = stale(&r, &wt);
    assert_eq!((code, v["counts"]["fresh"].as_u64()), (0, Some(1)), "{v}");
}

/// A unit gate world stamp vouched for lands with no --allow-stale, listed under built.stamped.
#[test]
fn land_of_a_stamped_unit_lands_it_and_lists_it() {
    let home = temp_home("built-stamp-land");
    let (repo, r, _copy, _pa) = owned_shelf_with(&home, SHARED_FEATURES);
    declare_builds(&repo, json!({"shelf": {"builder": "tools/Shelf.luau", "inputs": ["out/A.luau"]}}), &["tools/Shelf.luau"]);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "stamp", "--all"]);
    assert_eq!((code, v["stamped"][0]["id"].as_str()), (0, Some("shelf")), "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "stamp"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, v["state"].as_str(), world_units(&v)[0]["state"].as_str()), (0, Some("done"), Some("inserted")), "{v}");
    assert_eq!((v["built"]["stale"].clone(), v["built"]["stamped"].clone()), (json!([]), json!(["shelf"])), "{v}");
    assert!(v["warnings"].to_string().contains("stand on a record gate world stamp wrote, not on a build (shelf)"), "{v}");
}

/// `--allow-stale` lands a stale built unit and lists it; a pull from the shared place (not a
/// build) leaves its record alone.
#[test]
fn land_allow_stale_lands_it_and_lists_it() {
    let home = temp_home("built-land");
    let (repo, r, _copy, _pa) = owned_shelf_with(&home, SHARED_FEATURES);
    declare_builds(&repo, json!({"shelf": {"builder": "tools/Shelf.luau", "inputs": ["out/A.luau"]}}), &["tools/Shelf.luau"]);
    let shared = Arc::new(Mutex::new(Place::new()));
    add_generator(&mut shared.lock().unwrap());
    let attrs: Attrs = Arc::default();
    let _ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    // never built: refused whole, nothing written
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, v["state"].as_str()), (2, Some("refused")), "{v}");
    assert_eq!(v["built"]["stale"][0]["state"], "neverBuilt", "{v}");
    assert!(shared.lock().unwrap().unit_root("shelf").is_empty() && attrs.lock().unwrap().keys().all(|k| !k.starts_with("GateLanded_")), "{v}");
    // --allow-stale shelf lands it and says so
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init", "--allow-stale", "shelf"]);
    assert_eq!((code, v["state"].as_str(), world_units(&v)[0]["state"].as_str()), (0, Some("done"), Some("inserted")), "{v}");
    assert_eq!((v["built"]["allowedStale"].clone(), v["built"]["stale"][0]["id"].as_str()), (json!(["shelf"]), Some("shelf")), "{v}");
    assert!(v["warnings"].to_string().contains("--allow-stale: shelf lands as built"), "{v}");
    // a name that isn't a build here is an error
    let (code, v, _) = land(&r, &repo, "PC-A", &["--allow-stale", "nope", "--again"]);
    assert!(code == 1 && v["error"].as_str().unwrap().contains("--allow-stale nope"), "{v}");
    // a record, then a pull from the shared place: the record stays as it was
    let (code, v, _) = cli(&r, &repo, &["world", "pull", "shelf"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "record"]);
    // now fresh in main: it lands with no --allow-stale, whatever the worktree holds (an input
    // edited and not committed: the land reads main)
    std::fs::write(repo.join("out/A.luau"), "return 'edited, not committed'\n").unwrap();
    let (code, v, _) = land(&r, &repo, "PC-A", &["--again"]);
    assert_eq!((code, v["state"].as_str(), v["built"]["stale"].clone(), v["built"]["allowedStale"].clone()), (0, Some("done"), json!([]), json!([])), "{v}");
    let rec = repo.join("world/units/shelf.built.json");
    let before = std::fs::read(&rec).unwrap();
    shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(9, 9, 9)));
    let (code, v, _) = cli_env(&r, &repo, &["world", "pull", "shelf", "--from", "shared"], &[("GATE_MACHINE", "PC-A")]);
    assert_eq!((code, units(&v)[0]["state"].as_str()), (0, Some("pulled")), "{v}");
    assert!(units(&v)[0].get("built").is_none(), "{v}");
    assert_eq!(std::fs::read(&rec).unwrap(), before, "a pull from the shared place isn't a build");
}

fn omitted_shelf(name: &str) -> Landed {
    omitted_shelf_with(name, "Part")
}

fn omitted_shelf_with(name: &str, class: &str) -> Landed {
    omitted_units(name, &["Shelf"], class)
}

/// `folders` landed as units, each a plain one with a single instance of `class` (nothing
/// generated, no references out), then dropped by main; the land of that commit was `--code-only`.
fn omitted_units(name: &str, folders: &[&str], class: &str) -> Landed {
    let home = temp_home(name);
    let (repo, project) = land_repo(&home, "repo");
    register(&Copies::new(&home.join(".gate")), "a", Some(&repo));
    let r = start(&home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = copy.lock().unwrap();
        let ws = p.at("Workspace");
        for name in folders {
            let folder = p.dom.insert(ws, InstanceBuilder::new("Folder").with_name(*name));
            p.dom.insert(folder, InstanceBuilder::new(class).with_name("Sign"));
        }
    }
    let pa = Plugin::run(&r.base, &connect(&r, "a", &["world"]), copy.clone());
    for name in folders {
        let (code, v, _) = cli(&r, &repo, &["world", "add", &format!("Workspace.{name}")]);
        assert_eq!(code, 0, "{v}");
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "shelf"]);
    let shared = Arc::new(Mutex::new(Place::new()));
    let attrs: Attrs = Arc::default();
    let ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!(code, 0, "{v}");
    let l = Landed { repo, r, shared, attrs, copy, _pa: pa, _ps: ps };
    std::fs::write(l.repo.join("world/units.json"), "[]").unwrap();
    git(&l.repo, &["commit", "-qam", "omit shelf"]);
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &["--code-only"]);
    assert_eq!(code, 0, "{v}");
    assert!(record(&l.attrs)["world"]["units"]["shelf"].is_object());
    l
}

#[test]
fn omitted_unit_blocks_empty_plan_and_preserves_edits() {
    let l = omitted_shelf("retire-preserve");
    let before = l.record_text();
    let run = |args: &[&str], expected| {
        let (code, v, _) = land(&l.r, &l.repo, "PC-A", args);
        assert_eq!(code, expected, "{v}");
        let row = &v["world"]["retirements"][0];
        println!("{} {}", v["state"], row);
        assert_eq!(row["unit"], "shelf", "{v}");
        row.clone()
    };
    let asked = run(&["--dry-run"], 2);
    assert_eq!((asked["status"].as_str(), asked["reason"].as_str()), (Some("unchanged"), Some("choose --preserve-unit shelf or --remove-unit shelf")));
    assert_eq!(l.record_text(), before);
    assert_eq!(run(&["--partial","--force"], 2)["outcome"], "unresolved");
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(10,20,30)));
    let edited = l.shared.lock().unwrap().unit_bytes("shelf");
    let why = l.kept("edited");
    assert!(why.starts_with("it differs from what landed: Shelf.Sign: Color"), "{why}");
    // what else would keep it comes first
    let (ws, shelf, sign) = (p_at(&l.shared, "Workspace"), p_at(&l.shared, "Workspace.Shelf"), p_at(&l.shared, "Workspace.Shelf.Sign"));
    let link = l.shared.lock().unwrap().dom.insert(ws, InstanceBuilder::new("ObjectValue").with_name("Link").with_property("Value", sign));
    let why = l.kept("edited");
    assert!(why.starts_with("it differs from what landed: Workspace.Link.Value points into the unit, at Workspace.Shelf.Sign; Shelf.Sign: Color"), "{why}");
    l.shared.lock().unwrap().dom.destroy(link);
    // a part of theirs, and a copy of one of Git's: each said once
    let id = gid_of(&l.shared.lock().unwrap().dom, sign).unwrap();
    for (gid, words) in [(None, "Shelf.New [Part]: new, without a GateId, so Git doesn't have it"), (Some(id), "landed: Shelf.Sign [Part]: there more than once; Shelf.Sign: Color")] {
        let new = {
            let mut p = l.shared.lock().unwrap();
            let new = p.dom.insert(shelf, InstanceBuilder::new("Part").with_name("New"));
            set_attr(&mut p.dom, new, "GateId", gid.map(Variant::String));
            new
        };
        let why = l.kept("edited");
        assert!(why.starts_with("it differs from what landed: Shelf.Sign") && why.contains("Shelf.Sign: Color") && why.contains(words), "{why}");
        assert!(!["removed", "pull gives", "Workspace."].iter().any(|w| why.contains(w)), "{why}");
        l.shared.lock().unwrap().dom.destroy(new);
    }
    assert_eq!(l.record_text(), before);
    assert_eq!(run(&["--preserve-unit","shelf"], 0)["outcome"], "preserved");
    assert_eq!(l.shared.lock().unwrap().unit_bytes("shelf"), edited);
    assert!(record(&l.attrs)["world"]["units"]["shelf"].is_null());
}

/// Letting go of a unit needs only its mark, wherever it stands and whatever is tied to it. The
/// same unit isn't removed, and the reason says what is in the way.
#[test]
fn a_unit_is_let_go_wherever_it_stands() {
    let l = omitted_shelf("retire-let-go");
    let (text, _) = l.record_text();
    let ws = p_at(&l.shared, "Workspace");
    let folder = |p: &mut Place, name: &str| p.dom.insert(ws, InstanceBuilder::new("Folder").with_name(name));
    type Change<'a> = Box<dyn Fn(&mut Place) -> Vec<Ref> + 'a>;
    let rename = |p: &mut Place, from: &str, to: &str| {
        let r = p.at(from);
        p.dom.get_by_ref_mut(r).unwrap().name = to.into();
    };
    // (what is wrong, the reason, the change and what it added)
    let cases: Vec<(&str, &str, Change)> = vec![
        ("edited", "it differs from what landed: it stands at Workspace.Moved now, not at Workspace.Shelf", Box::new(|p| {
            rename(p, "Workspace.Shelf", "Moved");
            vec![]
        })),
        ("unchanged", "2 instances are at Workspace.Shelf: rename all but one", Box::new(|p| vec![folder(p, "Shelf")])),
        ("unverifiable", "several instances are marked as unit shelf (Workspace.Shelf, Workspace.Twin)", Box::new(|p| {
            let twin = folder(p, "Twin");
            set_attr(&mut p.dom, twin, "GateUnit", Some(Variant::String("shelf".into())));
            p.dom.get_by_ref_mut(twin).unwrap().properties.insert(ustr("Tags"), Variant::Tags(Tags::from(vec!["GateUnit".to_string()])));
            vec![twin]
        })),
        // a reference no path names is the first thing the reason says: the rest only shows it gone
        ("edited", "it differs from what landed: Workspace.Shelf.Link.Value -> Workspace.Post isn't recorded: 2 instances are at Workspace.Post", Box::new(|p| {
            let posts = [folder(p, "Post"), folder(p, "Post")];
            let shelf = p.at("Workspace.Shelf");
            let link = p.dom.insert(shelf, InstanceBuilder::new("ObjectValue").with_name("Link").with_property("Value", posts[0]));
            vec![link, posts[0], posts[1]]
        })),
    ];
    for (status, words, change) in cases {
        let added = change(&mut l.shared.lock().unwrap());
        let (code, row) = l.remove(&[]);
        assert_eq!((code, row["status"].as_str(), row["outcome"].as_str()), (2, Some(status), Some("unresolved")), "{row}");
        assert!(row["reason"].as_str().unwrap().starts_with(words), "{row}");
        let (stand, whole) = { let p = l.shared.lock().unwrap(); (p.unit_root("shelf"), subtree(&p.dom, p.dom.root_ref()).len()) };
        let (code, v, _) = land(&l.r, &l.repo, "PC-A", &["--preserve-unit", "shelf"]);
        assert_eq!((code, v["world"]["retirements"][0]["outcome"].as_str()), (0, Some("preserved")), "{v}");
        assert!(record(&l.attrs)["world"]["units"]["shelf"].is_null());
        // back to how it landed, stamp and all, for the next one
        let mut p = l.shared.lock().unwrap();
        assert_eq!((p.unit_root("shelf"), subtree(&p.dom, p.dom.root_ref()).len()), (stand, whole), "letting go wrote");
        added.into_iter().for_each(|r| p.dom.destroy(r));
        if resolve_path(&p.dom, "Workspace.Shelf").is_none() {
            rename(&mut p, "Workspace.Moved", "Shelf");
        }
        *l.attrs.lock().unwrap().iter_mut().find(|(k, _)| k.starts_with("GateLanded_")).unwrap().1 = text.clone();
    }
    l.gone();
}

/// A joint to a part outside is in no file of the unit: only a look at the place shows it.
#[test]
fn a_joint_to_a_part_outside_keeps_the_unit() {
    let l = omitted_shelf("retire-joint");
    let weld = {
        let mut p = l.shared.lock().unwrap();
        let (sign, ws) = (p.at("Workspace.Shelf.Sign"), p.at("Workspace"));
        let post = p.dom.insert(ws, InstanceBuilder::new("Part").with_name("Post"));
        p.dom.insert(sign, InstanceBuilder::new("Weld").with_name("Weld").with_property("Part0", sign).with_property("Part1", post))
    };
    assert_eq!(l.kept("unchanged"), "Workspace.Shelf.Sign.Weld has no GateId, so Git doesn't have it");
    set_attr(&mut l.shared.lock().unwrap().dom, weld, "GateId", Some(Variant::String("weld".into())));
    assert_eq!(l.kept("unchanged"), "Workspace.Shelf.Sign.Weld.Part1 points out of the unit, at Workspace.Post");
    l.shared.lock().unwrap().dom.destroy(weld);
    l.gone();
}

/// A unit someone deleted by hand is settled by any land. Something else at its path stays.
#[test]
fn a_unit_deleted_by_hand_is_settled_and_its_namesake_stays() {
    let l = omitted_shelf("retire-by-hand");
    {
        let mut p = l.shared.lock().unwrap();
        let (old, ws) = (p.at("Workspace.Shelf"), p.at("Workspace"));
        p.dom.destroy(old);
        p.dom.insert(ws, InstanceBuilder::new("Folder").with_name("Shelf"));
    }
    let (code, row) = l.remove(&[]);
    assert_eq!((code, row["status"].as_str(), row["outcome"].as_str()), (2, Some("missing"), Some("unresolved")), "{row}");
    let why = row["reason"].as_str().unwrap();
    assert!(why.contains("nothing in the place carries this unit's mark any more") && why.contains("Land without --remove-unit shelf"), "{why}");
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &[]);
    assert_eq!((code, v["world"]["retirements"][0]["outcome"].as_str()), (0, Some("missing")), "{v}");
    assert!(record(&l.attrs)["world"]["units"]["shelf"].is_null());
    assert!(resolve_path(&l.shared.lock().unwrap().dom, "Workspace.Shelf").is_some(), "gate deleted something it never landed");
}

/// Cleaning up tags or attributes takes a unit's mark off: gate can't be sure of it then, so it
/// neither deletes it nor lets go of it by itself, as it does for one that is gone.
#[test]
fn a_unit_that_lost_its_mark_waits_for_a_word() {
    let l = omitted_shelf("retire-lost-mark");
    let shelf = p_at(&l.shared, "Workspace.Shelf");
    let mark = |p: &mut Place, tag: bool, unit: bool| {
        let tags = if tag { vec!["GateUnit".to_string()] } else { vec![] };
        p.dom.get_by_ref_mut(shelf).unwrap().properties.insert(ustr("Tags"), Variant::Tags(Tags::from(tags)));
        set_attr(&mut p.dom, shelf, "GateUnit", unit.then(|| Variant::String("shelf".into())));
    };
    let before = l.record_text();
    for (unit, args) in [(true, &[][..]), (false, &[]), (false, &["--remove-unit", "shelf"])] {
        mark(&mut l.shared.lock().unwrap(), false, unit);
        let (code, v, _) = land(&l.r, &l.repo, "PC-A", args);
        let row = &v["world"]["retirements"][0];
        assert_eq!((code, row["status"].as_str(), row["outcome"].as_str()), (2, Some("unverifiable"), Some("unresolved")), "{v}");
        let why = row["reason"].as_str().unwrap();
        assert!(why.starts_with("what stands at Workspace.Shelf looks like it, but has lost the mark") && why.ends_with("or keep it with --preserve-unit shelf"), "{why}");
        assert_eq!(l.record_text(), before);
    }
    // put back, it goes
    let text = before.0.clone();
    mark(&mut l.shared.lock().unwrap(), true, true);
    l.gone();
    *l.attrs.lock().unwrap().iter_mut().find(|(k, _)| k.starts_with("GateLanded_")).unwrap().1 = text;
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &[]);
    assert_eq!((code, v["world"]["retirements"][0]["outcome"].as_str()), (0, Some("missing")), "{v}");
}

/// Main lands another unit where the dropped one still stands: the reason names it, and once a
/// person deleted the old one by hand, one land settles both.
#[test]
fn a_dropped_unit_in_the_way_of_a_new_one_is_deleted_by_hand() {
    let l = omitted_shelf("retire-overlap");
    {
        let mut p = l.copy.lock().unwrap();
        let old = p.at("Workspace.Shelf");
        p.dom.destroy(old);
        let ws = p.at("Workspace");
        let shelf = p.dom.insert(ws, InstanceBuilder::new("Folder").with_name("Shelf"));
        p.dom.insert(shelf, InstanceBuilder::new("Folder").with_name("Rack"));
    }
    let (code, v, _) = cli(&l.r, &l.repo, &["world", "add", "Workspace.Shelf.Rack"]);
    assert_eq!(code, 0, "{v}");
    git(&l.repo, &["add", "-A"]);
    git(&l.repo, &["commit", "-qm", "rack"]);
    for flag in ["--remove-unit", "--preserve-unit"] {
        let (code, v, _) = land(&l.r, &l.repo, "PC-A", &["--dry-run", flag, "shelf"]);
        let row = &v["world"]["retirements"][0];
        assert_eq!((code, row["outcome"].as_str()), (2, Some("unresolved")), "{v}");
        let why = row["reason"].as_str().unwrap();
        assert!(why.starts_with("main has unit rack at Workspace.Shelf.Rack: at, above or under this one's path. Delete this one by hand"), "{why}");
        assert!(why.ends_with("land once without rack in world/units.json and with --remove-unit shelf, then add it again"), "{why}");
    }
    {
        let mut p = l.shared.lock().unwrap();
        let (old, ws) = (p.at("Workspace.Shelf"), p.at("Workspace"));
        p.dom.destroy(old);
        p.dom.insert(ws, InstanceBuilder::new("Folder").with_name("Shelf"));
    }
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &[]);
    assert_eq!((code, v["world"]["retirements"][0]["outcome"].as_str(), unit_state(&v, "rack")["state"].as_str()), (0, Some("missing"), Some("inserted")), "{v}");
    let units = record(&l.attrs)["world"]["units"].clone();
    assert!(units["shelf"].is_null() && units["rack"].is_object(), "{units}");
}

#[test]
fn omitted_unit_verifies_removal_and_missing_root() {
    for remove in [true,false] {
        let l = omitted_shelf(if remove {"retire-remove"} else {"retire-missing"});
        let args: &[&str] = if remove { &["--remove-unit","shelf"] } else {
            let mut p = l.shared.lock().unwrap();
            let old = p.at("Workspace.Shelf");
            p.dom.destroy(old);
            &[]
        };
        let (code,v,_) = land(&l.r,&l.repo,"PC-A",args);
        assert_eq!(code,0,"{v}");
        let row = &v["world"]["retirements"][0];
        println!("{row}");
        assert_eq!(row["outcome"], if remove {"removed"} else {"missing"});
        assert!(l.shared.lock().unwrap().unit_root("shelf").is_empty());
        assert!(record(&l.attrs)["world"]["units"]["shelf"].is_null());
    }
}

/// StarterGui may point at a unit's StyleSheet in properties no plugin may read: gate can't tell.
#[test]
fn omitted_unit_with_a_style_sheet_isnt_removed() {
    let l = omitted_shelf_with("retire-style-sheet", "StyleSheet");
    let why = l.kept("unchanged");
    assert!(why.starts_with("it holds a StyleSheet (Workspace.Shelf.Sign)"), "{why}");
}

impl Landed {
    /// Main stops declaring the shelf (with what else changed in the worktree, committed too).
    fn omit(self) -> Landed {
        std::fs::write(self.repo.join("world/units.json"), "[]").unwrap();
        git(&self.repo, &["add", "-A"]);
        git(&self.repo, &["commit", "-qm", "omit shelf"]);
        self
    }

    /// `gate land --remove-unit shelf`: the exit code and the unit's row, which is the only one.
    fn remove(&self, args: &[&str]) -> (i32, Value) {
        let (code, v, _) = land(&self.r, &self.repo, "PC-A", &[&["--remove-unit", "shelf"], args].concat());
        let rows = v["world"]["retirements"].as_array().unwrap_or_else(|| panic!("{v}"));
        assert_eq!(rows.len(), 1, "{v}");
        (code, rows[0].clone())
    }

    /// A removal gate refuses: nothing written, the unit and its stamp as they were. Its reason.
    fn kept(&self, status: &str) -> String {
        let (before, bytes) = (self.record_text(), self.shared.lock().unwrap().unit_bytes("shelf"));
        let mut why = String::new();
        for args in [&["--dry-run"][..], &[]] {
            let (code, row) = self.remove(args);
            assert_eq!((code, row["status"].as_str(), row["outcome"].as_str()), (2, Some(status), Some("unresolved")), "{row}");
            assert_eq!(self.record_text(), before);
            assert!(self.shared.lock().unwrap().unit_bytes("shelf") == bytes, "the unit changed: {row}");
            why = row["reason"].as_str().unwrap().to_string();
        }
        why
    }

    /// A removal that goes through: only the unit is gone, and its stamp.
    fn gone(&self) {
        let paths = |unit: bool| {
            let p = self.shared.lock().unwrap();
            let inside: HashSet<Ref> = p.unit_root("shelf").into_iter().flat_map(|r| subtree(&p.dom, r)).collect();
            subtree(&p.dom, p.dom.root_ref()).into_iter().filter(|r| unit || !inside.contains(r)).map(|r| path_of(&p.dom, r)).collect::<Vec<_>>()
        };
        let (all, rest) = (paths(true), paths(false));
        assert!(all.len() > rest.len());
        let (code, row) = self.remove(&["--dry-run"]);
        assert_eq!((code, row["status"].as_str(), row["outcome"].as_str()), (0, Some("unchanged"), Some("planned")), "{row}");
        assert_eq!(paths(true), all, "a dry run wrote");
        let (code, row) = self.remove(&[]);
        assert_eq!((code, row["outcome"].as_str()), (0, Some("removed")), "{row}");
        assert_eq!(paths(true), rest);
        assert!(record(&self.attrs)["world"]["units"]["shelf"].is_null());
    }
}

#[test]
fn a_removed_unit_takes_what_its_model_generated_with_it() {
    let l = landed_shelf("retire-generated", SHARED_FEATURES).omit();
    // the boards were never compared: a regeneration may have made others
    {
        let mut p = l.shared.lock().unwrap();
        let shelf = p.at("Workspace.Shelf");
        shift_generated(&mut p.dom, shelf, Vector3::new(0.0, 5.0, 0.0));
    }
    l.gone();
}

/// Main drops a unit and the script that built it in one commit: the code push deletes the script
/// first, so the model points at nothing in the place by the time the unit goes.
#[test]
fn a_unit_and_its_generator_dropped_together_go_in_one_land() {
    let home = temp_home("retire-with-generator");
    let (repo, project) = land_repo(&home, "repo");
    std::fs::write(repo.join("out/Shelf.luau"), "return {}\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "shelf generator"]);
    register(&Copies::new(&home.join(".gate")), "a", Some(&repo));
    let r = start(&home, &project);
    let copy = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = copy.lock().unwrap();
        let root = p.dom.root_ref();
        let rs = p.dom.insert(root, InstanceBuilder::new("Folder").with_name("ReplicatedStorage"));
        let ts = p.dom.insert(rs, InstanceBuilder::new("Folder").with_name("TS"));
        let g = p.dom.insert(ts, InstanceBuilder::new("ModuleScript").with_name("Shelf"));
        build_shelf(&mut p, g);
    }
    let pa = Plugin::run(&r.base, &connect(&r, "a", &["world"]), copy.clone());
    let (code, v, _) = cli(&r, &repo, &["world", "add", "Workspace.Shelf", "--owned"]);
    assert_eq!(code, 0, "{v}");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "shelf"]);
    // a shared place that takes pushes: the generator arrives with the code
    let shared = Arc::new(Mutex::new(Place::reporting()));
    let attrs: Attrs = Arc::default();
    let ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");
    let generator = p_at(&shared, "ReplicatedStorage.TS.Shelf");
    assert_eq!(ref_prop(&shared.lock().unwrap(), "Workspace.Shelf", "Generator"), generator);

    std::fs::remove_file(repo.join("out/Shelf.luau")).unwrap();
    let l = Landed { repo, r, shared, attrs, copy, _pa: pa, _ps: ps }.omit();
    let find = |path: &str| resolve_path(&l.shared.lock().unwrap().dom, path);
    // a person gets in between: the code landed (the script is gone), the unit stays as they left it
    let sign = |c: u8| Variant::Color3uint8(Color3uint8::new(c, 0, 0));
    let theirs = sign(9);
    l.shared.lock().unwrap().before_apply.push(Box::new(move |p: &mut Place| p.set("Workspace.Shelf.Sign", "Color", theirs)));
    let (code, row) = l.remove(&[]);
    assert_eq!((code, row["outcome"].as_str()), (1, Some("unresolved")), "{row}");
    assert!(find("ReplicatedStorage.TS.Shelf").is_none() && find("Workspace.Shelf.Generated.Board2").is_some());
    let why = l.kept("edited");
    assert!(why.contains("Shelf.Sign: Color") && !why.contains("Generator"), "{why}");
    // (an older plugin lists no reference to a script that is gone: that is its doing, not an edit)
    l.shared.lock().unwrap().no_remove_units = true;
    assert!(l.kept("edited").contains("too old to remove units"));
    l.shared.lock().unwrap().no_remove_units = false;
    // put back, but its Generator emptied since (that is how Roblox says to keep hand work): it stays
    l.shared.lock().unwrap().set("Workspace.Shelf.Sign", "Color", sign(200));
    l.shared.lock().unwrap().set("Workspace.Shelf", "Generator", Variant::Ref(Ref::none()));
    let why = l.kept("unchanged");
    assert!(why.starts_with("Workspace.Shelf has generated parts but no Generator"), "{why}");
    // the next land takes it while its model points at a script that is no more
    l.shared.lock().unwrap().set("Workspace.Shelf", "Generator", Variant::Ref(generator));
    l.gone();
    assert!(find("ReplicatedStorage.TS.A").is_some());
}

/// What Studio and a unit's own generators did to it is nobody's edit, as for every other land.
/// What a person did keeps the unit, and the reason names it.
#[test]
fn a_removal_looks_past_studio_and_the_generators_but_not_past_a_person() {
    let home = temp_home("retire-nobodys-edits");
    let (repo, r, copy, pa) = owned_shelf(&home);
    let source = |text: &str| std::fs::write(repo.join("out/Wall.luau"), format!("return {{ Attributes = {{ {text} }} }}\n")).unwrap();
    source("RibPitch = 1");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "wall generator"]);
    {
        let mut p = copy.lock().unwrap();
        let g = add_module(&mut p, "Wall");
        let shelf = p.at("Workspace.Shelf");
        let wall = p.dom.insert(shelf, InstanceBuilder::new("ProceduralModel").with_name("Wall").with_property("Generator", g));
        set_attr(&mut p.dom, wall, "RibPitch", Some(Variant::Float64(1.0)));
        set_attr(&mut p.dom, wall, "Shade", Some(Variant::Float64(5.0)));
    }
    pull_and_commit(&r, &repo, "wall");
    let shared = Arc::new(Mutex::new(Place::new()));
    {
        let mut p = shared.lock().unwrap();
        add_generator(&mut p);
        add_module(&mut p, "Wall");
    }
    let attrs: Attrs = Arc::default();
    let ps = Plugin::shared(&r.base, &connect_place(&r, &attrs, "PC-A"), shared.clone(), attrs.clone());
    let (code, v, _) = land(&r, &repo, "PC-A", &["--init"]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("inserted")), "{v}");

    // Studio lists the children in another order and marks the model for a rebuild; a landed
    // change to the generator swaps the wall's attributes
    source("PanelWidth = 2.6, Shade = 4");
    git(&repo, &["commit", "-qam", "panels"]);
    let (code, v, _) = land(&r, &repo, "PC-A", &[]);
    assert_eq!(code, 0, "{v}");
    let wall = |name: &'static str, v: Option<f64>| move |p: &mut Place| set_attr_at(p, "Workspace.Shelf.Wall", name, v);
    {
        let mut p = shared.lock().unwrap();
        let (shelf, sign) = (p.at("Workspace.Shelf"), p.at("Workspace.Shelf.Sign"));
        p.dom.transfer_within(sign, shelf);
        p.set("Workspace.Shelf", "Dirty", Variant::Bool(true));
        wall("RibPitch", None)(&mut p);
        wall("PanelWidth", Some(2.6))(&mut p);
    }
    // this land's own code swaps them once more, between the plan and the removal
    source("Depth = 4");
    let l = Landed { repo: repo.clone(), r, shared, attrs, copy, _pa: pa, _ps: ps }.omit();

    // a person's own attribute, their own value for one the generator gave, and one main sets that
    // they set to what the generator would have given
    for (name, theirs, back) in [("Note", Some(1.0), None), ("PanelWidth", Some(3.0), Some(2.6)), ("Shade", Some(4.0), Some(5.0))] {
        wall(name, theirs)(&mut l.shared.lock().unwrap());
        let why = l.kept("edited");
        assert!(why.starts_with("it differs from what landed: Shelf.Wall: @") && why.contains(&format!("@{name}")), "{why}");
        assert!(!["RibPitch", "Dirty", "order", "more"].iter().any(|w| why.contains(w)), "{why}");
        wall(name, back)(&mut l.shared.lock().unwrap());
    }
    let (code, row) = l.remove(&["--dry-run"]);
    assert_eq!((code, row["status"].as_str(), row["outcome"].as_str()), (0, Some("unchanged"), Some("planned")), "{row}");
    l.shared.lock().unwrap().after_push.push(Box::new(move |p: &mut Place| {
        wall("PanelWidth", None)(p);
        wall("Depth", Some(4.0))(p);
    }));
    let (code, row) = l.remove(&[]);
    assert_eq!((code, row["outcome"].as_str()), (0, Some("removed")), "{row}");
    let p = l.shared.lock().unwrap();
    assert!(p.unit_root("shelf").is_empty() && p.after_push.is_empty());
}

fn set_attr_at(p: &mut Place, path: &str, name: &str, v: Option<f64>) {
    let r = p.at(path);
    set_attr(&mut p.dom, r, name, v.map(Variant::Float64));
}

#[test]
fn something_tied_to_what_a_model_generated_keeps_the_unit() {
    let l = landed_shelf("retire-generated-tied", SHARED_FEATURES).omit();
    for (parent, target, words) in [
        ("Workspace", "Workspace.Shelf.Generated.Board1", "Workspace.Link.Value points into the unit, at Workspace.Shelf.Generated.Board1"),
        ("Workspace.Shelf.Generated", "ServerStorage", "Workspace.Shelf.Generated.Link.Value points out of the unit, at ServerStorage"),
    ] {
        let link = {
            let mut p = l.shared.lock().unwrap();
            let (parent, target) = (p.at(parent), p.at(target));
            p.dom.insert(parent, InstanceBuilder::new("ObjectValue").with_name("Link").with_property("Value", target))
        };
        assert_eq!(l.kept("unchanged"), words);
        l.shared.lock().unwrap().dom.destroy(link);
    }
    l.gone();
}

/// Every later land keeps the module a person pointed a model at, and stamps it: only Git at the
/// commit that landed still says which one main gave it.
#[test]
fn a_generator_a_person_pointed_elsewhere_keeps_the_unit() {
    let l = landed_shelf("retire-pointed-elsewhere", SHARED_FEATURES);
    let shared = l.shared.clone();
    let mains = p_at(&shared, "ReplicatedStorage.Generators.Shelf");
    let theirs = add_module(&mut shared.lock().unwrap(), "Theirs");
    let point = |to: Ref| shared.lock().unwrap().set("Workspace.Shelf", "Generator", Variant::Ref(to));
    point(theirs);
    sign_change(&l.r, &l.repo, &l.copy, [1, 2, 3]);
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &[]);
    assert_eq!((code, unit_state(&v, "shelf")["state"].as_str()), (0, Some("merged")), "{v}");
    assert_eq!(record(&l.attrs)["world"]["units"]["shelf"]["refs"][0]["target"], "ReplicatedStorage.Generators.Theirs");
    let l = l.omit();
    for (to, now) in [(theirs, "ReplicatedStorage.Generators.Theirs"), (Ref::none(), "(empty)")] {
        point(to);
        let why = l.kept("edited");
        assert!(why.contains(&format!("reference Shelf.Generator: ReplicatedStorage.Generators.Shelf -> {now}")), "{why}");
    }
    point(mains);
    l.gone();
}

/// With its Generator cleared (in Git too) a model keeps what it holds, which is how Roblox says to
/// keep hand work in it. Nothing would make that again, and no land compares it.
#[test]
fn generated_parts_without_a_generator_keep_the_unit() {
    let l = landed_shelf("retire-no-generator", SHARED_FEATURES);
    l.copy.lock().unwrap().set("Workspace.Shelf", "Generator", Variant::Ref(Ref::none()));
    let (code, v, _) = cli(&l.r, &l.repo, &["world", "pull", "shelf"]);
    assert_eq!(code, 0, "{v}");
    git(&l.repo, &["commit", "-qam", "the shelf as it is"]);
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &[]);
    assert_eq!(code, 0, "{v}");
    assert!(ref_prop(&l.shared.lock().unwrap(), "Workspace.Shelf", "Generator").is_none(), "{v}");
    let why = l.omit().kept("unchanged");
    assert!(why.starts_with("Workspace.Shelf has generated parts but no Generator"), "{why}");
}

/// The first removal that fails stops the ones after it, and the land says which flags to give
/// again. Nothing goes either in a land that couldn't write another unit.
#[test]
fn a_removal_is_tried_only_while_the_land_goes_well() {
    let l = omitted_units("retire-two", &["Rack", "Shelf"], "Part");
    let units = || record(&l.attrs)["world"]["units"].clone();
    let before = units();
    let color = |c: u8| Variant::Color3uint8(Color3uint8::new(c, 0, 0));
    let rows = |v: &Value| v["world"]["retirements"].as_array().unwrap().iter().map(|r| ["unit", "outcome", "reason"].map(|k| r[k].as_str().unwrap_or("").to_string())).collect::<Vec<_>>();
    l.shared.lock().unwrap().before_apply.push(Box::new(move |p: &mut Place| p.set("Workspace.Rack.Sign", "Color", color(9))));
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &["--remove-unit", "shelf", "--remove-unit", "rack"]);
    assert_eq!((code, v["state"].as_str()), (1, Some("incomplete")), "{v}");
    assert_eq!(rows(&v), [["rack", "unresolved", "it was changed right after gate read it"], ["shelf", "unresolved", "not tried: rack before it couldn't be settled"]]);
    assert!(v["error"].as_str().unwrap().ends_with("not settled yet: rack, shelf (world.retirements says why). Land again with --remove-unit rack --remove-unit shelf"), "{v}");
    assert_eq!(units(), before);

    // main takes the rack back with a colour of its own: a clash, so only the rest lands, and the
    // shelf waits
    let old: Value = serde_json::from_str(&git(&l.repo, &["show", "HEAD~1:world/units.json"])).unwrap();
    let rack: Vec<&Value> = old.as_array().unwrap().iter().filter(|u| u["id"] == "rack").collect();
    std::fs::write(l.repo.join("world/units.json"), serde_json::to_string(&rack).unwrap()).unwrap();
    l.copy.lock().unwrap().set("Workspace.Rack.Sign", "Color", color(90));
    let (code, v, _) = cli(&l.r, &l.repo, &["world", "pull", "rack"]);
    assert_eq!(code, 0, "{v}");
    git(&l.repo, &["add", "-A"]);
    git(&l.repo, &["commit", "-qm", "rack again"]);
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &["--partial", "--remove-unit", "shelf"]);
    assert_eq!((code, v["state"].as_str(), unit_state(&v, "rack")["state"].as_str()), (2, Some("incomplete"), Some("refused")), "{v}");
    assert_eq!(rows(&v), [["shelf", "unresolved", "not tried: another world unit or terrain box of this land didn't land (see world.units and world.terrain)"]]);
    assert!(v["error"].as_str().unwrap().ends_with("Dropped units not settled yet: shelf (world.retirements says why). Land again with --remove-unit shelf"), "{v}");
    assert_eq!(units(), before);
    assert_eq!(l.shared.lock().unwrap().unit_root("shelf").len(), 1);

    // once the clash is settled the same flag takes it
    l.shared.lock().unwrap().set("Workspace.Rack.Sign", "Color", color(90));
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &["--remove-unit", "shelf"]);
    assert_eq!((code, &rows(&v)[0][..2]), (0, &["shelf".to_string(), "removed".to_string()][..]), "{v}");
    assert!(units()["shelf"].is_null() && units()["rack"].is_object());
}

/// What someone does to the unit while the land runs (here while the code goes in) keeps it, and so
/// does another instance in its place, even one that is the same in everything.
#[test]
fn a_unit_changed_while_the_land_ran_stays() {
    let l = omitted_shelf("retire-during");
    let color = |c: u8| Variant::Color3uint8(Color3uint8::new(c, 0, 0));
    let was = prop_at(&l.shared, "Workspace.Shelf.Sign", "Color");
    let recolored: Hook = Box::new(move |p| p.set("Workspace.Shelf.Sign", "Color", color(9)));
    let pasted: Hook = Box::new(|p| {
        let file: WeakDom = rbx_binary::from_reader(&p.unit_bytes("shelf")[..]).unwrap();
        let (old, ws) = (p.at("Workspace.Shelf"), p.at("Workspace"));
        p.dom.destroy(old);
        copy_in(&file, file.get_by_ref(file.root_ref()).unwrap().children()[0], &mut p.dom, ws);
    });
    for (code, change, words) in [
        ("return 1\n", recolored, "it changed during this land, so it stays: it differs from what landed: Shelf.Sign: Color"),
        ("return 2\n", pasted, "another instance stands there now than when this land began: land again"),
    ] {
        std::fs::write(l.repo.join("out/A.luau"), code).unwrap();
        git(&l.repo, &["commit", "-qam", "code"]);
        l.shared.lock().unwrap().after_push.push(change);
        let (exit, row) = l.remove(&[]);
        assert_eq!((exit, row["outcome"].as_str()), (1, Some("unresolved")), "{row}");
        assert!(row["reason"].as_str().unwrap().starts_with(words), "{row}");
        let mut p = l.shared.lock().unwrap();
        assert_eq!(p.unit_root("shelf").len(), 1);
        let sign = p.at("Workspace.Shelf.Sign");
        let props = &mut p.dom.get_by_ref_mut(sign).unwrap().properties;
        match &was {
            Some(v) => props.insert(ustr("Color"), v.clone()),
            None => props.remove(&ustr("Color")),
        };
    }
    l.gone();
}

/// A flag for a unit that doesn't wait stops the land and says why; so does a unit this project
/// didn't land, or landed from a commit main lost. Nothing is written.
#[test]
fn removals_are_for_units_this_main_landed_and_dropped() {
    let l = omitted_shelf("retire-flags");
    let (text, _) = l.record_text();
    let refused = |args: &[&str]| {
        let before = l.record_text();
        let (code, v, _) = land(&l.r, &l.repo, "PC-A", args);
        assert_eq!((code, l.record_text() == before), (2, true), "{v}");
        assert_eq!(l.shared.lock().unwrap().unit_root("shelf").len(), 1);
        v
    };
    for (args, words) in [
        (["--remove-unit", "lamp", "--remove-unit", "shelf"], "--remove-unit lamp: no landed unit of that name waits here (waiting: shelf)."),
        (["--preserve-unit", "shelf", "--remove-unit", "shelf"], "--remove-unit shelf: named more than once: choose one flag for it."),
    ] {
        let v = refused(&args);
        let why = v["error"].as_str().unwrap();
        assert!(why.starts_with(words) && why.ends_with("Nothing was written"), "{v}");
    }
    let install = |change: &dyn Fn(&mut Value)| {
        let mut rec: Value = serde_json::from_str(&text).unwrap();
        change(&mut rec);
        *l.attrs.lock().unwrap().iter_mut().find(|(k, _)| k.starts_with("GateLanded_")).unwrap().1 = rec.to_string();
    };
    let sha = record(&l.attrs)["world"]["units"]["shelf"]["sha"].as_str().unwrap().to_string();
    let lost = git(&l.repo, &["commit-tree", &format!("{sha}^{{tree}}"), "-p", &sha, "-m", "lost"]).trim().to_string();
    let reason = |args: &[&str], status: &str| {
        let v = refused(args);
        let row = &v["world"]["retirements"][0];
        assert_eq!((row["status"].as_str(), row["outcome"].as_str()), (Some(status), Some("unresolved")), "{v}");
        row["reason"].as_str().unwrap().to_string()
    };
    let by_hand = "gate won't delete it: delete it by hand in the shared Studio (with the person's yes) and land again, or keep it with --preserve-unit shelf";
    // (an adopt on a branch that isn't merged yet looks like this, with or without a flag)
    install(&|rec| rec["world"]["units"]["shelf"]["sha"] = json!(lost));
    for args in [&["--remove-unit", "shelf"][..], &[]] {
        assert_eq!(reason(args, "unchanged"), format!("it was landed or adopted from {}, which main doesn't contain. If that is on a branch that isn't merged yet, merge it and land again. Otherwise {by_hand}", &lost[..7]));
    }
    install(&|rec| rec["project"] = json!("other.project.json"));
    assert_eq!(reason(&["--remove-unit", "shelf"], "unchanged"), format!("the last land here came from another project file (other.project.json), so {by_hand}"));
    assert_eq!(reason(&[], "unchanged"), "choose --preserve-unit shelf or --remove-unit shelf");
    // a record gate can't use: which attribute it is, and what to do about it
    install(&|rec| rec["world"]["units"]["shelf"]["fp"] = json!(""));
    let why = reason(&[], "unverifiable");
    assert!(why.contains("ServerStorage's attribute GateLanded_") && why.contains("under world.units.shelf") && why.contains("A newer gate may have written it"), "{why}");
    install(&|rec| rec["world"]["units"]["odd"] = json!(5));
    let v = refused(&[]);
    let why = v["error"].as_str().unwrap();
    assert!(why.starts_with("the place's landed record (ServerStorage's attribute GateLanded_") && why.contains("nothing was written. A newer gate may have written it"), "{v}");
    // another project of the repo landed it and still has it
    let old = git(&l.repo, &["show", "HEAD~1:world/units.json"]);
    std::fs::create_dir_all(l.repo.join("attic/world/units")).unwrap();
    std::fs::write(l.repo.join("attic/world/units.json"), &old).unwrap();
    std::fs::rename(l.repo.join("world/units/shelf.rbxm"), l.repo.join("attic/world/units/shelf.rbxm")).unwrap();
    git(&l.repo, &["add", "-A"]);
    git(&l.repo, &["commit", "-qm", "attic"]);
    let attic = git(&l.repo, &["rev-parse", "HEAD"]).trim().to_string();
    install(&|rec| rec["world"]["units"]["shelf"]["sha"] = json!(attic));
    for args in [&["--remove-unit", "shelf"][..], &[]] {
        let why = reason(args, "unchanged");
        assert!(why.starts_with("it belongs to another project of this repo: attic/world/units.json in main still has it."), "{why}");
    }
    git(&l.repo, &["reset", "-q", "--hard", "HEAD~1"]);
    install(&|_| ());
    // main declares it again
    std::fs::write(l.repo.join("world/units.json"), old).unwrap();
    git(&l.repo, &["commit", "-qam", "shelf again"]);
    let v = refused(&["--remove-unit", "shelf"]);
    assert!(v["error"].as_str().unwrap().starts_with("--remove-unit shelf: main's world/units.json still has it: take it out there first"), "{v}");
}

/// It could forget which instance it read, so gate refuses before anything is written: a plain unit
/// as well as one a model built something in.
#[test]
fn an_older_plugin_removes_nothing_and_the_reason_says_what_to_do() {
    let built = landed_shelf("retire-old-built", SHARED_FEATURES).omit();
    let plain = omitted_shelf("retire-old-plain");
    for l in [&built, &plain] {
        l.shared.lock().unwrap().no_remove_units = true;
        let why = l.kept("unchanged");
        assert!(why.contains("too old to remove units") && why.contains("`gate plugin install`") && why.contains("restart its Studio"), "{why}");
    }
    // with the new one loaded, the same command goes through
    built.shared.lock().unwrap().no_remove_units = false;
    built.gone();
    // letting go of a unit needs no newer one, but for one that was moved
    let rename = |from: &str, to: &str| {
        let r = p_at(&plain.shared, from);
        plain.shared.lock().unwrap().dom.get_by_ref_mut(r).unwrap().name = to.into();
    };
    rename("Workspace.Shelf", "Moved");
    let (code, row) = plain.remove(&[]);
    assert!(code == 2 && row["reason"].as_str().unwrap().contains("too old to remove units"), "{row}");
    let (code, v, _) = land(&plain.r, &plain.repo, "PC-A", &["--preserve-unit", "shelf"]);
    let why = v["world"]["retirements"][0]["reason"].as_str().unwrap();
    assert!(code == 2 && why.starts_with("it isn't the one thing at Workspace.Shelf any more") && why.contains("`gate plugin install`"), "{v}");
    rename("Workspace.Moved", "Shelf");
    let (code, v, _) = land(&plain.r, &plain.repo, "PC-A", &["--preserve-unit", "shelf"]);
    assert_eq!((code, v["world"]["retirements"][0]["outcome"].as_str()), (0, Some("preserved")), "{v}");
    assert!(record(&plain.attrs)["world"]["units"]["shelf"].is_null());
    assert_eq!(plain.shared.lock().unwrap().unit_root("shelf").len(), 1);
}

#[test]
fn retirement_racing_edit_withholds_delivery_and_keeps_stamp() {
    let l = omitted_shelf("retire-race");
    let before = record(&l.attrs)["world"]["units"].clone();
    l.shared.lock().unwrap().before_apply.push(Box::new(|p: &mut Place| {
        p.set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(8, 9, 10)));
    }));
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &["--remove-unit", "shelf"]);
    assert_eq!((code, v["state"].as_str()), (1, Some("incomplete")), "{v}");
    assert!(v["error"].as_str().unwrap().ends_with("Land again with --remove-unit shelf"), "{v}");
    let row = &v["world"]["retirements"][0];
    println!("{} {row}", v["state"]);
    assert_eq!(row["outcome"], "unresolved");
    assert_eq!(record(&l.attrs)["world"]["units"], before);
    assert_eq!(l.shared.lock().unwrap().unit_root("shelf").len(), 1);
}

#[test]
fn retirement_protects_merged_edits_without_a_valid_mirror() {
    let l = omitted_shelf("retire-merged");
    let mut rec = record(&l.attrs);
    let stamp = &mut rec["world"]["units"]["shelf"];
    let git_file = gate::land::git_bytes(&l.repo, &["cat-file", "blob", stamp["blob"].as_str().unwrap()]).unwrap();
    let fingerprint = |bytes: &[u8]| gate::world::tree::Tree::read(bytes).unwrap().fingerprint();
    let edited = {
        let mut p = l.shared.lock().unwrap();
        p.set("Workspace.Shelf.Sign", "Color", Variant::Color3uint8(Color3uint8::new(7, 8, 9)));
        p.unit_bytes("shelf")
    };
    // A merge stamped the result with the person's colour, while the Git file lacks it.
    stamp["fp"] = json!(fingerprint(&edited));
    assert_ne!(stamp["fp"], fingerprint(&git_file));
    rec["world"].as_object_mut().unwrap().remove("mirror");
    let install = |rec: &Value| {
        let mut attrs = l.attrs.lock().unwrap();
        let (_, text) = attrs.iter_mut().find(|(k, _)| k.starts_with("GateLanded_")).unwrap();
        *text = rec.to_string();
    };
    install(&rec);
    let check = |args: &[&str], status: &str| {
        let before = l.record_text();
        let (code, v, _) = land(&l.r, &l.repo, "PC-A", args);
        let row = &v["world"]["retirements"][0];
        println!("{} {row}", v["state"]);
        assert_eq!(code, 2, "{v}");
        assert_eq!(v["state"], "refused");
        assert_eq!(row["status"], status);
        assert_eq!(row["outcome"], "unresolved");
        assert_eq!(l.record_text(), before);
        assert_eq!(l.shared.lock().unwrap().unit_bytes("shelf"), edited);
        row["reason"].as_str().unwrap().to_string()
    };
    check(&["--dry-run", "--remove-unit", "shelf"], "edited");
    check(&["--remove-unit", "shelf"], "edited");
    rec["world"]["units"]["shelf"]["blob"] = json!("0".repeat(40));
    install(&rec);
    let why = check(&["--remove-unit", "shelf"], "unverifiable");
    assert!(why.starts_with("gate can't read from this clone how it landed (commit ") && why.contains("`git fetch`") && why.contains(&format!("`git cat-file -e {}`", "0".repeat(40))), "{why}");
    let (code, v, _) = land(&l.r, &l.repo, "PC-A", &["--preserve-unit", "shelf"]);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["world"]["retirements"][0]["outcome"], "preserved");
    assert_eq!(l.shared.lock().unwrap().unit_bytes("shelf"), edited);
    assert!(record(&l.attrs)["world"]["units"]["shelf"].is_null());
    println!("Verified refusal kept the stamp and edited bytes. Explicit preservation released only the stamp.");
}

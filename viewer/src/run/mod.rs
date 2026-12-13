//! Running a model's code (phase 6, design section 5): `--run <path>` runs a ProceduralModel's
//! Generator, or a Script or ModuleScript, in a sandbox and the viewer shows the tree it
//! leaves. Nothing is written back to any file, and nothing runs unless asked.
//!
//! Spike S10's route B: Luau through mlua with our own API over the loaded `WeakDom`
//! ([`inst`], [`types`], [`random`]), a fresh VM for each run ([`engine`]) on a thread of its
//! own, under [`Limits`]. The cross-check's fixes: destroyed instances and the root are handled
//! as Roblox does or with a plain Luau error (never a panic), pivots don't recurse, names and
//! values are charged to a byte budget on write and on Clone, and the run is inside
//! `catch_unwind`.
//!
//! The tree a run works on is the file's, staged: a model's roots go under a `Workspace` (as
//! in a place), the project's code goes beside it ([`outside`]); all of that is taken out again
//! after, as are services the code asked for. When the run fails in any way the file is read
//! again, so what is shown is the file as saved, never a tree half changed.

pub mod engine;
pub mod inst;
pub mod outside;
pub mod random;
pub mod types;

use std::path::Path;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use mlua::prelude::*;
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use serde::Serialize;

use crate::load::{paths_fit, Kind, LoadError, Loaded, PATHS};
use engine::{Failed, Job};
use inst::{is_a, World};
use outside::Outside;
use types::CFrame;

/// What one run may take.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub time: Duration,
    /// Luau's own memory.
    pub lua_bytes: usize,
    /// Instances made (`Instance.new` and every one `Clone` copies).
    pub instances: usize,
    /// Names, values, attributes and tags written or cloned.
    pub bytes: usize,
    /// One script's Source: Luau's compiler takes about 70 times as much memory, outside
    /// `lua_bytes`, and can't be stopped by the clock (a 200 MB one: 14 GB and 35 s).
    pub source: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { time: Duration::from_secs(5), lua_bytes: 256 << 20, instances: 100_000, bytes: 256 << 20, source: 4 << 20 }
    }
}

/// When a run must stop. Luau's interrupt looks at it between instructions; loops in Rust
/// look at it themselves.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    pub start: Instant,
    pub end: Instant,
    pub limit: Duration,
}

impl Clock {
    pub fn new(limit: Duration) -> Clock {
        let start = Instant::now();
        Clock { start, end: start + limit, limit }
    }
    pub fn stopped(&self) -> String {
        format!("stopped: still running after {:.1} s", self.limit.as_secs_f64())
    }
    pub fn check(&self) -> LuaResult<()> {
        if Instant::now() > self.end {
            return Err(LuaError::runtime(self.stopped()));
        }
        Ok(())
    }
}

pub(crate) fn clock(lua: &Lua) -> Clock {
    *lua.app_data_ref::<Clock>().expect("the run's clock is set")
}

/// The JSON's `ran`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Ran {
    /// The path `--run` named (or the window's selection).
    pub script: String,
    pub class: String,
    pub ok: bool,
    pub error: Option<RunError>,
    pub ms: f64,
    /// Calls that did nothing here, what isn't computed, what was printed.
    pub notes: Vec<String>,
    /// What the code asked for that isn't computed (also in `notes`): it changes the picture,
    /// so the modes put it in the report's `notes` too.
    #[serde(skip)]
    pub approx: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunError {
    pub message: String,
    pub script: Option<String>,
    pub line: Option<u32>,
}

impl From<Failed> for RunError {
    fn from(f: Failed) -> RunError {
        RunError { message: f.message, script: f.script, line: f.line }
    }
}

impl Ran {
    fn failed(script: &str, class: &str, message: String, notes: Vec<String>) -> Ran {
        Ran { script: script.into(), class: class.into(), ok: false, error: Some(RunError { message, script: None, line: None }), ms: 0.0, notes, approx: vec![] }
    }
    /// One line for the window's bar and the text summary.
    pub fn line(&self) -> String {
        match &self.error {
            None => format!("Ran {} in {:.0} ms", self.script, self.ms),
            Some(e) => {
                let at = match (&e.script, e.line) {
                    (Some(s), Some(l)) => format!(" ({s}, line {l})"),
                    _ => String::new(),
                };
                format!("{} didn't run to the end: {}{at}. Shown as saved", self.script, e.message)
            }
        }
    }
}

/// Whether this class can be run: what the window's button and `--run` take.
pub fn runnable(class: &str) -> bool {
    class == "ProceduralModel" || is_a(class, "Script") || is_a(class, "ModuleScript")
}

/// The dot path of `r` from the file's root (as `--focus` and `--select` take them).
pub fn path_of(dom: &WeakDom, r: Ref) -> String {
    path_below(dom, r, dom.root_ref())
}

/// The dot path of `r` from `top` (a model file's staged Workspace is no part of its paths).
pub fn path_below(dom: &WeakDom, r: Ref, top: Ref) -> String {
    let root = dom.root_ref();
    let mut names = vec![];
    let mut at = r;
    let mut size = 0usize;
    while at.is_some() && at != root && at != top {
        let Some(i) = dom.get_by_ref(at) else { break };
        size += i.name.len() + 1;
        if size > 64 << 10 || names.len() > 10_000 {
            names.push("...".to_string());
            break;
        }
        names.push(i.name.clone());
        at = i.parent();
    }
    names.reverse();
    names.join(".")
}

/// Every instance at a dot path from the root, in tree order (paths repeat).
pub fn find_path(dom: &WeakDom, path: &str) -> Vec<Ref> {
    let mut at = vec![dom.root_ref()];
    for name in path.split('.') {
        at = at.iter().filter_map(|r| dom.get_by_ref(*r)).flat_map(|i| i.children().iter().copied().filter(|c| dom.get_by_ref(*c).is_some_and(|c| c.name == name))).collect();
        if at.is_empty() {
            break;
        }
    }
    at
}

/// What staging put into the tree, to take out after.
struct Staged {
    /// A model's roots, moved under a made `Workspace`.
    workspace: Option<Ref>,
    mounted: Vec<Ref>,
}

fn stage(dom: &mut WeakDom, kind: Kind, outside: &Outside, notes: &mut Vec<String>) -> Staged {
    let root = dom.root_ref();
    let workspace = (kind == Kind::Model).then(|| {
        let roots = dom.root().children().to_vec();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace"));
        for r in roots {
            dom.transfer_within(r, ws);
        }
        ws
    });
    let mounted = outside.mount(dom, notes);
    Staged { workspace, mounted }
}

fn unstage(dom: &mut WeakDom, s: Staged, made: &[Ref]) {
    let root = dom.root_ref();
    for r in s.mounted.iter().chain(made) {
        if *r != root && dom.get_by_ref(*r).is_some() {
            dom.destroy(*r);
        }
    }
    if let Some(ws) = s.workspace.filter(|w| dom.get_by_ref(*w).is_some()) {
        for r in dom.get_by_ref(ws).map(|i| i.children().to_vec()).unwrap_or_default() {
            dom.transfer_within(r, root);
        }
        dom.destroy(ws);
    }
}

/// Runs what is at `target` in `loaded` with the code `outside` adds, and gives back the tree
/// to show and what came of the run. On any failure that tree is `reload()`, the file as
/// saved. Errors only when the file can't be read again.
pub fn run(mut loaded: Loaded, target: &str, outside: &Outside, limits: &Limits, reload: &dyn Fn() -> Result<Loaded, LoadError>) -> Result<(Loaded, Ran), LoadError> {
    run_nth(loaded_take(&mut loaded), target, 0, outside, limits, reload)
}

fn loaded_take(l: &mut Loaded) -> Loaded {
    std::mem::replace(l, Loaded { dom: WeakDom::new(InstanceBuilder::new("DataModel")), format: l.format, kind: l.kind, warnings: vec![] })
}

/// [`run`] on the `nth` instance at `target` (the window picks one of several of a path).
pub fn run_nth(mut loaded: Loaded, target: &str, nth: usize, outside: &Outside, limits: &Limits, reload: &dyn Fn() -> Result<Loaded, LoadError>) -> Result<(Loaded, Ran), LoadError> {
    let found = find_path(&loaded.dom, target);
    let mut notes = vec![];
    let Some(&r) = found.get(nth) else {
        let why = format!("nothing at {target} (a dot path from the file's root, as --focus and --select take them)");
        return Ok((loaded, Ran::failed(target, "", why, notes)));
    };
    if found.len() > 1 {
        notes.push(format!("{} instances have the path {target}; number {} ran", found.len(), nth + 1));
    }
    let class = loaded.dom.get_by_ref(r).map(|i| i.class.to_string()).unwrap_or_default();
    if !runnable(&class) {
        let why = format!("{target} is a {class}: --run takes a ProceduralModel, a Script or a ModuleScript");
        return Ok((loaded, Ran::failed(target, &class, why, notes)));
    }
    let mut staged = stage(&mut loaded.dom, loaded.kind, outside, &mut notes);
    let job = if class == "ProceduralModel" {
        let dom = &mut loaded.dom;
        let module = match dom.get_by_ref(r).and_then(|i| i.properties.get(&"Generator".into())) {
            Some(Variant::Ref(g)) if dom.get_by_ref(*g).is_some_and(|g| g.class == "ModuleScript") => *g,
            _ => {
                let why = if outside.project.is_none() {
                    "its Generator isn't in this file, and no gate project was found above it to take the code from".to_string()
                } else {
                    "its Generator isn't in this file or in the project's built files (build the project, then run again)".to_string()
                };
                unstage(dom, staged, &[]);
                return Ok((loaded, Ran::failed(target, &class, why, notes)));
            }
        };
        // Generated output is built around the origin, then moved to the model's pivot (S10).
        let pivot = match dom.get_by_ref(r).and_then(|i| i.properties.get(&"WorldPivotData".into())) {
            Some(Variant::OptionalCFrame(Some(c))) => CFrame::from_dom(c),
            _ => CFrame::ID,
        };
        let old: Vec<Ref> = dom.get_by_ref(r).map(|i| i.children().iter().copied().filter(|c| dom.get_by_ref(*c).is_some_and(|c| c.class == "GeneratedFolder")).collect()).unwrap_or_default();
        let name = old.first().and_then(|o| dom.get_by_ref(*o)).map(|o| o.name.clone()).unwrap_or_else(|| "Generated".into());
        for o in old {
            dom.destroy(o);
        }
        let folder = dom.insert(r, InstanceBuilder::new("GeneratedFolder").with_name(name));
        Job::Generate { model: r, folder, module, pivot }
    } else if is_a(&class, "ModuleScript") {
        Job::Module(r)
    } else {
        Job::Script(r)
    };
    let start = Instant::now();
    let top = staged.workspace.unwrap_or(Ref::none());
    let outcome = execute(std::mem::replace(&mut loaded.dom, WeakDom::new(InstanceBuilder::new("DataModel"))), job, limits, top);
    let ms = start.elapsed().as_secs_f64() * 1e3;
    let failed = |message: String, notes: Vec<String>| -> Result<(Loaded, Ran), LoadError> {
        let ran = Ran { script: target.into(), class: class.clone(), ok: false, error: Some(RunError { message, script: None, line: None }), ms, notes, approx: vec![] };
        Ok((reload()?, ran))
    };
    let ended = match outcome {
        Ok(e) => e,
        Err(why) => return failed(why, notes),
    };
    notes.extend(ended.notes.lines());
    let approx: Vec<String> = ended.notes.approx.iter().cloned().collect();
    if let Some(e) = ended.error {
        let ran = Ran { script: target.into(), class: class.clone(), ok: false, error: Some(e.into()), ms, notes, approx: vec![] };
        return Ok((reload()?, ran));
    }
    let mut world = ended.world;
    world.sweep();
    let made = std::mem::take(&mut world.services_made);
    let mut dom = world.dom;
    unstage(&mut dom, std::mem::replace(&mut staged, Staged { workspace: None, mounted: vec![] }), &made);
    // What a run leaves is held to what a file may hold.
    if !paths_fit(&dom, PATHS) {
        return failed("the code's instances are nested too deep, or their names are too long, to show".into(), notes);
    }
    loaded.dom = dom;
    Ok((loaded, Ran { script: target.into(), class, ok: true, error: None, ms, notes, approx }))
}

/// The run on its own thread (room for deep trees, and the window stays live), inside
/// `catch_unwind`. Err: why it gave nothing back.
fn execute(dom: WeakDom, job: Job, limits: &Limits, top: Ref) -> Result<engine::Ended, String> {
    let limits = *limits;
    let (send, got) = channel();
    let spawned = std::thread::Builder::new().name("gate-view run".into()).stack_size(64 << 20).spawn(move || {
        let mut world = World::new(dom, limits.instances, limits.bytes);
        if top.is_some() {
            world.top = top;
        }
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine::run(world, job, &limits)));
        let _ = send.send(r.map_err(|p| p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default()));
    });
    if spawned.is_err() {
        return Err("the viewer couldn't start a thread to run it".into());
    }
    // Every loop in Rust looks at the clock, so this is only for what can't be foreseen.
    match got.recv_timeout(limits.time + Duration::from_secs(30)) {
        Ok(Ok(e)) => Ok(e),
        Ok(Err(p)) => Err(format!("the viewer failed while running it ({p}); this is a gate bug, please report it")),
        Err(_) => Err("the code didn't stop when its time was up".into()),
    }
}

/// `--run` on a file as the modes run it: loads, finds the project's code, runs, and on a
/// failure reads the file again.
pub fn run_path(file: &Path, target: &str, nth: usize) -> Result<(Loaded, Ran), LoadError> {
    let loaded = crate::load::load_path(file)?;
    let outside = Outside::find(file);
    run_nth(loaded, target, nth, &outside, &Limits::default(), &|| crate::load::load_path(file))
}

#[cfg(test)]
pub(crate) mod tests;

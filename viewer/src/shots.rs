//! Headless modes (phase 1b): `--shot`, `--shots`, `--info` and their JSON (design section 1).
//!
//! One path for all three: [`load_scene`] reads the file and builds the [`Scene`] (with the
//! assets `--assets` allows, see `stock.rs`), dropping the
//! decoded DOM before any GPU work (S1: the DOM is the memory cost); [`target_bounds`] picks
//! what the named views frame (`--focus`); [`render_views`] renders every camera on one
//! [`Offscreen`] (one adapter per process); [`report`] is the JSON. `--info` never opens a GPU
//! adapter. The golden tests (`viewer/tests/goldens.rs`) call [`render_views`] too, so they
//! test the pixels `--shot` writes.
//!
//! JSON choices the design left open (written into `docs/design/viewer.md`, "Phase 1b"):
//! every mode gives the same keys (`--info`: `shots: []`, `adapter: null`); a shot's `view` is
//! the view's name, or null for an explicit `--camera`; `path` is where the PNG was written
//! (`<dir>/<view>.png` for `--shots`, as given for `--shot`); `--focus` adds
//! `focus: {path, bounds}` (without it, `framed` is there when terrain goes on past what the
//! views frame), and a `--focus` with nothing drawn at or under it is exit 1.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::camera::{resolve, Camera, CameraSpec, View};
use crate::cli::{Args, Failure, Mode};
use crate::fetch::Until;
use crate::load::load_path;
use crate::render::{encode_png, AdapterInfo, Offscreen};
use crate::run::Ran;
use crate::scene::{scene_of, Bounds, Scene};
use crate::stock::{with_stock, Stock};

/// One rendered image.
pub struct Image {
    /// The named view, or None for an explicit camera.
    pub view: Option<View>,
    /// The camera used (framed, for a named view).
    pub camera: Camera,
    pub width: u32,
    pub height: u32,
    /// RGBA8 sRGB, top row first.
    pub rgba: Vec<u8>,
}

/// A written shot, for the JSON.
pub struct Written {
    pub path: PathBuf,
    pub image: Image,
}

/// `--shot`, `--shots` or `--info` as the binary runs them: [`run`] plus the
/// `associationStale` warning, which reads the user's registry, and the assets `--assets`
/// allows, from the user's cache and sign-in (never call this in a test).
pub fn run_for_cli(args: &Args) -> Result<Value, Failure> {
    // Renewing the sign-in can take a minute: not when gate may stop this process in it.
    with_stock(args.assets, run_limit() >= Duration::from_secs(180), |stock| run_with(args, crate::assoc::stale_warning(), stock))
}

/// `--shot`, `--shots` or `--info`. Without `--json` prints a short text summary to stdout.
/// Reads no registry and no assets (tests call this).
pub fn run(args: &Args) -> Result<Value, Failure> {
    run_with(args, None, &Stock::Off)
}

fn run_with(args: &Args, stale: Option<String>, stock: &Stock) -> Result<Value, Failure> {
    let (file, specs, out): (&Path, Vec<CameraSpec>, Out) = match &args.mode {
        Mode::Shot { file, out, camera } => (file, vec![*camera], Out::File(out.clone())),
        Mode::Shots { file, dir, views } => (file, views.iter().map(|v| CameraSpec::View(*v)).collect(), Out::Dir(dir.clone())),
        Mode::Info { file } => (file, vec![], Out::None),
        _ => unreachable!("shots::run takes --shot, --shots or --info"),
    };
    let (scene, ran) = load_scene_run(file, &args.hide, stock, args.run.as_deref())?;
    let bounds = target_bounds(&scene, args.focus.as_deref())?;
    let file_s = file.display().to_string();
    let (written, adapter) = if matches!(out, Out::None) {
        (vec![], None)
    } else {
        let off = Offscreen::new(args.adapter).map_err(Failure::error)?;
        let gs = off.upload(&scene);
        let images = render_views(&off, &gs, &specs, bounds.as_ref(), args.size)?;
        drop(gs);
        let written = write_images(&out, images)?;
        (written, Some(off.adapter().clone()))
    };
    let mut v = report(&scene, &file_s, args.focus.as_deref().map(|p| (p, bounds.as_ref())), &written, adapter.as_ref());
    // `associationStale` (design section 2): nothing when gate-view isn't registered.
    if let (Some(w), Some(ws)) = (stale, v["warnings"].as_array_mut()) {
        ws.push(Value::String(w));
    }
    if let Some(ran) = ran {
        add_ran(&mut v, &ran);
    }
    if !args.json {
        print!("{}", text(&v));
    }
    Ok(v)
}

enum Out {
    None,
    File(PathBuf),
    Dir(PathBuf),
}

/// What `gate view` gives the whole run before it stops it, read as it reads it.
fn run_limit() -> Duration {
    limit_of(std::env::var("GATE_VIEW_TIMEOUT_SECS").ok().as_deref())
}

fn limit_of(set: Option<&str>) -> Duration {
    let secs = set.and_then(|s| s.trim().parse::<f64>().ok()).filter(|s| s.is_finite() && *s > 0.0);
    Duration::try_from_secs_f64(secs.unwrap_or(300.0)).unwrap_or(Duration::MAX)
}

/// The longest a headless run waits for assets: half of it, as the pictures still have to be
/// drawn.
fn patience() -> Duration {
    (run_limit() / 2).min(Duration::from_secs(120))
}

/// `ran` in the JSON (`--run`). A run that didn't end well is exit 1, with the line in
/// `warnings` and `error`: the pictures and counts are then of the file as saved.
pub fn add_ran(v: &mut Value, ran: &Ran) {
    let o = v.as_object_mut().expect("the report is an object");
    o.insert("ran".into(), json!([ran]));
    // What the code's run didn't compute changes the picture.
    if let Some(ns) = o.get_mut("notes").and_then(Value::as_array_mut) {
        ns.extend(ran.approx.iter().cloned().map(Value::String));
    }
    if !ran.ok {
        if let Some(ws) = o.get_mut("warnings").and_then(Value::as_array_mut) {
            ws.push(Value::String(ran.line()));
        }
        o.insert("error".into(), Value::String(ran.line()));
        o.insert("exitCode".into(), json!(crate::cli::EXIT_ERROR));
    }
}

/// Reads `file` and builds its scene with the assets in `stock`; the decoded DOM is dropped
/// before this returns.
pub fn load_scene(file: &Path, hide: &[String], stock: &Stock) -> Result<Scene, Failure> {
    load_scene_run(file, hide, stock, None).map(|s| s.0)
}

/// [`load_scene`], after running what `run` names (`--run`) when given.
pub fn load_scene_run(file: &Path, hide: &[String], stock: &Stock, run: Option<&str>) -> Result<(Scene, Option<Ran>), Failure> {
    let (loaded, ran) = match run {
        Some(target) => crate::run::run_path(file, target, 0).map(|(l, r)| (l, Some(r))),
        None => load_path(file).map(|l| (l, None)),
    }
    .map_err(|e| Failure::error(e.0))?;
    let (mut scene, stop) = (None, AtomicBool::new(false));
    let until = Until { deadline: Some(Instant::now() + patience()), stop: &stop };
    let fetched = stock.run(hide, &until, None, &mut |opts| scene = Some(scene_of(&loaded, opts)));
    drop(loaded);
    let mut scene = scene.expect("a stock builds at least once");
    match fetched {
        Ok(n) => scene.assets.fetched = n,
        Err(e) if e.nobody => scene.warnings.push("assets weren't fetched: nobody is signed in; run gate login, then this again".into()),
        Err(e) => scene.warnings.push(format!("assets weren't fetched: {}", e.message)),
    }
    Ok((scene, ran))
}

/// What the named views frame: `--focus`'s drawn parts, else [`Scene::framed`] (None when
/// nothing is drawn: the camera frames a 4-stud box at the origin).
pub fn target_bounds(scene: &Scene, focus: Option<&str>) -> Result<Option<Bounds>, Failure> {
    let Some(path) = focus else { return Ok(scene.framed()) };
    match scene.bounds_under(path) {
        Some(b) => Ok(Some(b)),
        None => Err(Failure::error(format!(
            "--focus {path}: nothing drawn at or under that path (a dot path from the file's root, e.g. {}; \
             parts under --hide, with Transparency 1, or in a place outside Workspace aren't drawn). Run --info --json to see the drawn paths' bounds and counts",
            scene.draws.first().map(|d| d.path.as_str()).unwrap_or("Model.Part")
        ))),
    }
}

/// Renders each camera spec at `size`, named views framed to `bounds`.
pub fn render_views(off: &Offscreen, gs: &crate::render::GpuScene, specs: &[CameraSpec], bounds: Option<&Bounds>, size: (u32, u32)) -> Result<Vec<Image>, Failure> {
    let (w, h) = size;
    let aspect = w as f32 / h as f32;
    specs
        .iter()
        .map(|spec| {
            let camera = resolve(*spec, bounds, aspect);
            let rgba = off.render_rgba(gs, &camera, w, h).map_err(Failure::error)?;
            let view = match spec {
                CameraSpec::View(v) => Some(*v),
                CameraSpec::Explicit(_) => None,
            };
            Ok(Image { view, camera, width: w, height: h, rgba })
        })
        .collect()
}

fn write_images(out: &Out, images: Vec<Image>) -> Result<Vec<Written>, Failure> {
    let mut written = vec![];
    for image in images {
        let path = match out {
            Out::File(p) => p.clone(),
            Out::Dir(d) => d.join(format!("{}.png", image.view.map(View::name).unwrap_or("shot"))),
            Out::None => unreachable!("no images without an output"),
        };
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| Failure::error(format!("can't create the folder {}: {e}; pick another output path", parent.display())))?;
        }
        let png = encode_png(&image.rgba, image.width, image.height);
        std::fs::write(&path, png).map_err(|e| Failure::error(format!("can't write {}: {e}; pick another output path", path.display())))?;
        written.push(Written { path, image });
    }
    Ok(written)
}

/// The JSON of design section 1: the scene's report plus `shots`, `adapter` (null for
/// `--info`) and, with `--focus`, `focus`.
pub fn report(scene: &Scene, file: &str, focus: Option<(&str, Option<&Bounds>)>, shots: &[Written], adapter: Option<&AdapterInfo>) -> Value {
    let mut v = serde_json::to_value(scene.report(file)).expect("the report serializes");
    let o = v.as_object_mut().expect("the report is an object");
    let shots: Vec<Value> = shots
        .iter()
        .map(|s| {
            json!({
                "path": s.path.display().to_string(),
                "view": s.image.view.map(View::name),
                "width": s.image.width,
                "height": s.image.height,
                "camera": s.image.camera.json(),
            })
        })
        .collect();
    o.insert("shots".into(), Value::Array(shots));
    o.insert("adapter".into(), serde_json::to_value(adapter).expect("adapter serializes"));
    if let Some((path, b)) = focus {
        o.insert("focus".into(), json!({"path": path, "bounds": b}));
    } else if scene.framed() != scene.bounds {
        o.insert("framed".into(), json!(scene.framed()));
    }
    v
}

/// The text output (no `--json`): what was written, the counts, what is approximated.
pub fn text(v: &Value) -> String {
    let mut s = String::new();
    for shot in v["shots"].as_array().into_iter().flatten() {
        let cam = &shot["camera"];
        let f = |a: &Value| a.as_array().map(|x| x.iter().map(|n| format!("{:.2}", n.as_f64().unwrap_or(0.0))).collect::<Vec<_>>().join(",")).unwrap_or_default();
        s += &format!("wrote {} ({}x{}, camera pos={};look={};fov={})\n", shot["path"].as_str().unwrap_or(""), shot["width"], shot["height"], f(&cam["pos"]), f(&cam["look"]), cam["fov"]);
    }
    let c = &v["counts"];
    s += &format!(
        "{} {}: {} instances, {} parts; drawn {}, approximated {}, not drawn {}\n",
        v["kind"].as_str().unwrap_or(""),
        v["file"].as_str().unwrap_or(""),
        c["instances"],
        c["parts"],
        c["drawn"],
        c["approximated"],
        c["notDrawn"]
    );
    if let Some(b) = v["bounds"].as_object() {
        s += &format!("bounds: min {} max {} size {}\n", b["min"], b["max"], b["size"]);
    }
    if v["framed"].is_object() {
        s += "framed: the parts, not all of the terrain (--focus on the terrain's path frames it)\n";
    }
    if let Some(t) = v["approximatedTotals"].as_object().filter(|t| !t.is_empty()) {
        let list: Vec<String> = t.iter().map(|(k, n)| format!("{k} {n}")).collect();
        s += &format!("approximated: {} (drawn as boxes, simplified or left out; --json lists them)\n", list.join(", "));
    }
    if let Some(t) = v["assets"]["missingTotals"].as_object().filter(|t| !t.is_empty()) {
        let list: Vec<String> = t.iter().map(|(k, n)| format!("{k} {n}")).collect();
        let hint = if t.contains_key("notCached") { " (--assets fetch downloads what isn't cached)" } else { "" };
        s += &format!("assets missing: {}{hint}\n", list.join(", "));
    }
    for r in v["ran"].as_array().into_iter().flatten() {
        if r["error"].is_null() {
            s += &format!("ran {} in {:.0} ms\n", r["script"].as_str().unwrap_or(""), r["ms"].as_f64().unwrap_or(0.0));
        }
        for n in r["notes"].as_array().into_iter().flatten().take(20) {
            s += &format!("run note: {}\n", n.as_str().unwrap_or(""));
        }
    }
    for n in v["notes"].as_array().into_iter().flatten() {
        s += &format!("note: {}\n", n.as_str().unwrap_or(""));
    }
    if let Some(a) = v["adapter"].as_object() {
        s += &format!("adapter: {} ({}{})\n", a["name"].as_str().unwrap_or(""), a["backend"].as_str().unwrap_or(""), if a["software"] == true { ", software" } else { "" });
    }
    // A failed run's line is also the error, which the caller prints.
    for w in v["warnings"].as_array().into_iter().flatten().filter(|w| **w != v["error"]) {
        s += &format!("warning: {}\n", w.as_str().unwrap_or(""));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::parse;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-view-shots-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A model file: Root > Base (block), Nested > Tower (wedge), Mesh (MeshPart).
    fn model_file(dir: &Path) -> PathBuf {
        use rbx_dom_weak::types::{CFrame, Color3uint8, Matrix3, Vector3};
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let m = dom.insert(top, InstanceBuilder::new("Model").with_name("Root"));
        let p = |class: &str, name: &str, pos: [f32; 3], size: [f32; 3]| {
            InstanceBuilder::new(class)
                .with_name(name)
                .with_property("Size", Vector3::new(size[0], size[1], size[2]))
                .with_property("CFrame", CFrame::new(Vector3::new(pos[0], pos[1], pos[2]), Matrix3::identity()))
                .with_property("Color", Color3uint8::new(90, 140, 200))
        };
        dom.insert(m, p("Part", "Base", [0., 0., 0.], [8., 1., 8.]));
        let n = dom.insert(m, InstanceBuilder::new("Model").with_name("Nested"));
        dom.insert(n, p("WedgePart", "Tower", [2., 2., 2.], [2., 3., 2.]));
        dom.insert(m, p("MeshPart", "Mesh", [-2., 1., -2.], [1., 1., 1.]));
        let mut bytes = vec![];
        rbx_binary::to_writer(&mut bytes, &dom, &[m]).unwrap();
        let f = dir.join("m.rbxm");
        std::fs::write(&f, bytes).unwrap();
        f
    }

    fn args(a: &[&str]) -> Args {
        parse(std::iter::once("gate-view").chain(a.iter().copied()), None).unwrap()
    }

    #[test]
    fn shots_info_json_has_every_key_and_no_adapter() {
        let d = scratch("info");
        let f = model_file(&d);
        let fs = f.to_str().unwrap();
        let v = run(&args(&[fs, "--info", "--json"])).unwrap();
        for k in ["file", "kind", "shots", "bounds", "counts", "approximated", "approximatedTotals", "notDrawnTotals", "assets", "adapter", "warnings"] {
            assert!(v.get(k).is_some(), "missing {k}: {v}");
        }
        assert_eq!(v["file"], fs);
        assert_eq!(v["kind"], "model");
        assert_eq!(v["shots"], json!([]));
        assert_eq!(v["adapter"], Value::Null);
        assert_eq!(v["counts"], json!({"instances": 5, "parts": 3, "drawn": 2, "approximated": 1, "notDrawn": 2}));
        assert_eq!(v["approximated"], json!([{"path": "Root.Mesh", "class": "MeshPart", "why": "meshAsBox", "detail": "drawn as a box of its Size, which is off when the mesh isn't centred on the part: it names no mesh"}]));
        assert_eq!(v["approximatedTotals"], json!({"meshAsBox": 1}));
        assert_eq!(v["bounds"]["min"], json!([-4.0, -0.5, -4.0]));
        assert!(v.get("focus").is_none());
        // --focus adds the focused bounds; one that matches nothing is exit 1.
        let v = run(&args(&[fs, "--info", "--focus", "Root.Nested"])).unwrap();
        assert_eq!(v["focus"], json!({"path": "Root.Nested", "bounds": {"min": [1.0, 0.5, 1.0], "max": [3.0, 3.5, 3.0], "size": [2.0, 3.0, 2.0]}}));
        let e = run(&args(&[fs, "--info", "--focus", "Root.Nope"])).unwrap_err();
        assert_eq!(e.code, 1);
        assert!(e.message.contains("--focus Root.Nope: nothing drawn"), "{}", e.message);
        // --hide takes a subtree out of the drawing and the bounds.
        let v = run(&args(&[fs, "--info", "--hide", "Root.Nested"])).unwrap();
        assert_eq!(v["counts"]["drawn"], 1);
        assert_eq!(v["bounds"]["max"], json!([4.0, 1.5, 4.0]));
        // An unreadable file is exit 1 with a message naming it.
        let bad = d.join("bad.rbxm");
        std::fs::write(&bad, b"<roblox!\x89\xff\x0d\x0a\x1a\x0a\x00\x00garbage").unwrap();
        let e = run(&args(&[bad.to_str().unwrap(), "--info"])).unwrap_err();
        assert_eq!(e.code, 1);
        let e = run(&args(&[d.join("missing.rbxm").to_str().unwrap(), "--info"])).unwrap_err();
        assert!(e.code == 1 && e.message.contains("can't read"), "{}", e.message);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn shots_info_runs_the_code_only_when_asked() {
        let d = scratch("run");
        let f = d.join("stairs.rbxm");
        let l = crate::run::tests::staircase_file(true);
        let mut bytes = vec![];
        rbx_binary::to_writer(&mut bytes, &l.dom, l.dom.root().children()).unwrap();
        std::fs::write(&f, bytes).unwrap();
        let fs = f.to_str().unwrap();
        // No flag, no code: the saved part alone, and no `ran`.
        let v = run(&args(&[fs, "--info", "--json"])).unwrap();
        assert_eq!((v["counts"]["parts"].as_u64(), v.get("ran")), (Some(1), None));
        let v = run(&args(&[fs, "--info", "--json", "--run", "Stairs"])).unwrap();
        assert_eq!(v["counts"]["parts"], 4, "{v}");
        assert_eq!(v["ran"][0]["ok"], true);
        assert_eq!(v["ran"][0]["script"], "Stairs");
        assert!(v.get("exitCode").is_none() && v.get("error").is_none());
        assert!(text(&v).contains("ran Stairs in"), "{}", text(&v));
        // A failed run is exit 1 and shows the file as saved.
        let v = run(&args(&[fs, "--info", "--json", "--run", "Code.Steps"])).unwrap();
        assert_eq!(v["ran"][0]["ok"], true, "a module that returns a table runs: {v}");
        let v = run(&args(&[fs, "--info", "--json", "--run", "Stairs.Nope"])).unwrap();
        assert_eq!((v["exitCode"].as_i64(), v["counts"]["parts"].as_u64()), (Some(1), Some(1)), "{v}");
        assert!(v["error"].as_str().unwrap().contains("nothing at Stairs.Nope"), "{v}");
        assert!(v["warnings"][0].as_str().unwrap().starts_with("Stairs.Nope didn't run to the end"), "{v}");
        assert!(!text(&v).contains("warning: Stairs.Nope"), "said once, as the error: {}", text(&v));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn shots_run_puts_what_isnt_computed_in_the_notes() {
        let ran = |approx: Vec<String>, ok: bool| crate::run::Ran { script: "M".into(), class: "ProceduralModel".into(), ok, error: None, ms: 1.0, notes: approx.clone(), approx };
        let mut v = json!({"notes": [], "warnings": []});
        add_ran(&mut v, &ran(vec!["SubtractAsync: solid modelling isn't computed".into()], true));
        assert_eq!(v["notes"], json!(["SubtractAsync: solid modelling isn't computed"]));
        assert!(v.get("error").is_none());
        let mut v = json!({"notes": [], "warnings": []});
        add_ran(&mut v, &ran(vec![], true));
        assert_eq!(v["notes"], json!([]));
    }

    /// `--assets cache` asks nobody, `--assets fetch` gets what is missing, once.
    #[test]
    fn shots_info_reads_the_cache_and_fetches_when_asked() {
        use crate::cache::Cache;
        use crate::fetch::{tests::Tokens, Fetcher};
        let dir = scratch("assets");
        let (file, cache, fake) = (dir.join("m.rbxm"), Cache::new(dir.join("cache")), crate::stock::tests::shop());
        let dom = crate::stock::tests::model();
        let mut bytes = vec![];
        rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
        std::fs::write(&file, bytes).unwrap();
        fake.files.lock().unwrap().remove(&4);
        fake.api.lock().unwrap().insert(4, vec![(200, vec![], r#"{"errors":[{"code":403}]}"#.into())]);
        let args = parse(["gate-view", file.to_str().unwrap(), "--info", "--json"], None).unwrap();
        let info = |tokens: Vec<&'static str>, fetch: bool| {
            let sign_in = Tokens(std::sync::Mutex::new(tokens));
            let f = Fetcher { http: &fake, sign_in: &sign_in, apis: crate::fetch::tests::APIS, cache: &cache };
            run_with(&args, None, &if fetch { Stock::Fetch(f) } else { Stock::Cache(&cache) }).unwrap()
        };
        let v = info(vec!["T"], false);
        assert_eq!(v["assets"]["missing"], json!({"notCached": [1, 2, 4]}));
        assert!(text(&v).contains("assets missing: notCached 3 (--assets fetch"), "{}", text(&v));
        let v = info(vec![], true);
        assert!(v["warnings"][0].as_str().unwrap().contains("gate login"), "{}", v["warnings"]);
        assert!(fake.asked.lock().unwrap().is_empty());
        // B's image is asked for once its mesh is there.
        let v = info(vec!["T"], true);
        assert_eq!(v["assets"], json!({"drawn": 3, "fetched": 3, "missing": {"noAccess": [4]}, "missingTotals": {"noAccess": 1}}));
        assert_eq!((&v["warnings"], &v["approximated"][0]["reason"]), (&json!([]), &json!("noAccess")));
        assert!(text(&v).contains("assets missing: noAccess 1\n"), "{}", text(&v));
        let asked = fake.asked.lock().unwrap().len();
        let v = info(vec!["T"], true);
        assert_eq!((&v["assets"]["drawn"], &v["assets"]["fetched"], &v["assets"]["missing"]), (&json!(3), &json!(0), &json!({"noAccess": [4]})));
        assert_eq!(fake.asked.lock().unwrap().len(), asked, "the refusal is remembered too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `approximated` lists at most 50; the totals and counts cover every one.
    #[test]
    fn shots_time_limit_is_read_as_gate_reads_it() {
        let secs = |s| limit_of(s).as_secs_f64();
        assert_eq!((secs(Some(" 2.5 ")), secs(Some("600"))), (2.5, 600.0));
        for s in [None, Some(""), Some("0"), Some("-1"), Some("nan"), Some("x")] {
            assert_eq!(secs(s), 300.0, "{s:?}");
        }
        assert_eq!(limit_of(Some("1e300")), Duration::MAX);
    }

    #[test]
    fn shots_info_lists_50_approximations_and_counts_all() {
        use rbx_dom_weak::types::{CFrame, Matrix3, Vector3};
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let d = scratch("cap");
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let top = dom.root_ref();
        let m = dom.insert(top, InstanceBuilder::new("Model").with_name("Root"));
        for k in 0..60 {
            dom.insert(
                m,
                InstanceBuilder::new("MeshPart")
                    .with_name(format!("M{k}"))
                    .with_property("Size", Vector3::new(1., 1., 1.))
                    .with_property("CFrame", CFrame::new(Vector3::new(k as f32 * 2., 0., 0.), Matrix3::identity())),
            );
        }
        let mut bytes = vec![];
        rbx_binary::to_writer(&mut bytes, &dom, &[m]).unwrap();
        let f = d.join("many.rbxm");
        std::fs::write(&f, bytes).unwrap();
        let v = run(&args(&[f.to_str().unwrap(), "--info", "--json"])).unwrap();
        assert_eq!(v["approximated"].as_array().unwrap().len(), 50);
        assert_eq!(v["approximated"][49]["path"], "Root.M49");
        assert_eq!(v["approximatedTotals"], json!({"meshAsBox": 60}));
        assert_eq!(v["counts"], json!({"instances": 61, "parts": 60, "drawn": 0, "approximated": 60, "notDrawn": 1}));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn shots_text_summary_names_counts_and_approximations() {
        let d = scratch("text");
        let f = model_file(&d);
        let v = run(&args(&[f.to_str().unwrap(), "--info", "--json"])).unwrap();
        let t = text(&v);
        assert!(t.contains("model ") && t.contains("5 instances, 3 parts; drawn 2, approximated 1, not drawn 2"), "{t}");
        assert!(t.contains("approximated: meshAsBox 1"), "{t}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Software adapter only: --shots writes one PNG per view, --shot takes an explicit camera.
    #[cfg(windows)]
    #[test]
    fn shots_write_pngs_and_json_on_the_software_adapter() {
        let d = scratch("render");
        let f = model_file(&d);
        let fs = f.to_str().unwrap();
        let out = d.join("out");
        let v = run(&args(&[fs, "--shots", out.to_str().unwrap(), "--views", "iso,front,top", "--size", "64x48", "--adapter", "software", "--json"])).unwrap();
        assert_eq!(v["adapter"]["software"], true, "{v}");
        assert_eq!(v["adapter"]["backend"], "dx12");
        let shots = v["shots"].as_array().unwrap();
        assert_eq!(shots.len(), 3);
        for (s, view) in shots.iter().zip(["iso", "front", "top"]) {
            assert_eq!(s["view"], view);
            assert_eq!((s["width"].as_u64(), s["height"].as_u64()), (Some(64), Some(48)));
            let p = PathBuf::from(s["path"].as_str().unwrap());
            assert_eq!(p, out.join(format!("{view}.png")));
            let info = png::Decoder::new(std::io::Cursor::new(std::fs::read(&p).unwrap())).read_info().unwrap().info().clone();
            assert_eq!((info.width, info.height), (64, 48));
            assert_eq!(s["camera"]["fov"], 70.0);
        }
        // front: the camera on the -Z side, looking at the bounds' centre.
        let front = &shots[1]["camera"];
        assert!(front["pos"][2].as_f64().unwrap() < -4.0 && front["look"] == json!([0.0, 1.5, 0.0]), "{front}");
        // --shot with an explicit camera: view null, camera given back as passed.
        let one = d.join("deep/one.png");
        let v = run(&args(&[fs, "--shot", one.to_str().unwrap(), "--size", "40x30", "--camera", "pos=10,10,-10;look=0,0,0;fov=50", "--adapter", "software", "--json"])).unwrap();
        let s = &v["shots"][0];
        assert_eq!(s["view"], Value::Null);
        assert_eq!(s["camera"], json!({"pos": [10.0, 10.0, -10.0], "look": [0.0, 0.0, 0.0], "fov": 50.0}));
        assert!(one.is_file());
        // A --focus that matches nothing fails before any adapter is opened.
        let e = run(&args(&[fs, "--shot", one.to_str().unwrap(), "--focus", "Root.Nope", "--adapter", "software"])).unwrap_err();
        assert_eq!(e.code, 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}

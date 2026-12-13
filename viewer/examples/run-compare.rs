//! Dev-only check of `--run` against what Studio saved: runs every ProceduralModel in the
//! model files of a folder (a gate project's `world/units`) and compares what its Generator
//! makes with the GeneratedFolder the file holds, as spike S10 did (parts' Size, Color,
//! Material, Transparency, Shape, Anchored, CanCollide, CastShadow, Massless, CFrame within
//! 2e-3; welds by name). Reads only; nothing from the folder is kept.
//!
//! `cargo run -p gate-view --release --example run-compare -- <folder> [-v] [--only <file stem>]`

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use gate_view::load::load_path;
use gate_view::run::outside::Outside;
use gate_view::run::{find_path, path_of, run_nth, Limits};
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{Instance, WeakDom};

const PROPS: [&str; 9] = ["Size", "Color", "Material", "Transparency", "Shape", "Anchored", "CanCollide", "CastShadow", "Massless"];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(dir) = args.first().filter(|a| !a.starts_with('-')).map(PathBuf::from) else {
        eprintln!("usage: run-compare <folder of model files> [-v]");
        std::process::exit(2);
    };
    let verbose = args.iter().any(|a| a == "-v");
    // `--only <file stem>`: that file alone, every difference listed.
    let only = args.iter().position(|a| a == "--only").and_then(|i| args.get(i + 1)).cloned();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).expect("the folder reads").filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().is_some_and(|x| x == "rbxm" || x == "rbxmx")).collect();
    files.sort();
    // module -> (runs, ran, exact, ms)
    let mut by: BTreeMap<String, (usize, usize, usize, f64)> = BTreeMap::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let (mut runs, mut ran, mut exact) = (0, 0, 0);
    for f in files.iter().filter(|f| only.as_ref().is_none_or(|o| f.file_stem().is_some_and(|s| s.to_string_lossy() == *o))) {
        let Ok(saved) = load_path(f) else { continue };
        let outside = Outside::find(f);
        let models: Vec<(String, usize)> = {
            let mut seen: HashMap<String, usize> = HashMap::new();
            saved
                .dom
                .descendants()
                .filter(|i| i.class == "ProceduralModel")
                .map(|i| {
                    let p = path_of(&saved.dom, i.referent());
                    let n = seen.entry(p.clone()).or_default();
                    *n += 1;
                    (p, *n - 1)
                })
                .collect()
        };
        for (path, nth) in models {
            runs += 1;
            let reload = || load_path(f);
            let Ok(fresh) = load_path(f) else { continue };
            let module = generator_name(&saved.dom, &path, nth, &outside);
            let entry = by.entry(module.clone()).or_default();
            entry.0 += 1;
            let (out, r) = match run_nth(fresh, &path, nth, &outside, &Limits::default(), &reload) {
                Ok(x) => x,
                Err(e) => {
                    *errors.entry(e.0).or_default() += 1;
                    continue;
                }
            };
            entry.3 += r.ms;
            if !r.ok {
                let e = r.error.map(|e| e.message).unwrap_or_default();
                *errors.entry(format!("{module}: {}", e.lines().next().unwrap_or(""))).or_default() += 1;
                continue;
            }
            ran += 1;
            entry.1 += 1;
            let (Some(a), Some(b)) = (folder(&out.dom, &path, nth), folder(&saved.dom, &path, nth)) else { continue };
            let mut d = Diff::default();
            compare(&out.dom, a, &saved.dom, b, "", &mut d);
            if d.clean() {
                exact += 1;
                entry.2 += 1;
            } else if only.is_some() {
                println!("{path}#{nth} ({module}): {r:?}");
                for l in d.props.iter().chain(&d.missing.iter().map(|m| format!("missing {m}")).collect::<Vec<_>>()).chain(&d.extra.iter().map(|m| format!("extra {m}")).collect::<Vec<_>>()) {
                    println!("  {l}");
                }
            } else if verbose {
                println!("{} {path}#{nth} ({module}): {} missing, {} extra, first: {:?}", f.file_name().unwrap().to_string_lossy(), d.missing.len(), d.extra.len(), d.props.iter().chain(&d.missing).chain(&d.extra).take(3).collect::<Vec<_>>());
            }
        }
    }
    for (m, (n, r, e, ms)) in &by {
        println!("{m}: {n} models, {r} ran, {e} exact, {:.0} ms each", ms / (*r).max(1) as f64);
    }
    for (e, n) in &errors {
        println!("failed {n}x: {e}");
    }
    println!("total: {runs} models, {ran} ran, {exact} exact");
}

fn generator_name(dom: &WeakDom, path: &str, nth: usize, outside: &Outside) -> String {
    let Some(r) = find_path(dom, path).get(nth).copied() else { return "?".into() };
    let Some(i) = dom.get_by_ref(r) else { return "?".into() };
    if let Some(Variant::Ref(g)) = i.properties.get(&"Generator".into()) {
        if let Some(g) = dom.get_by_ref(*g) {
            return g.name.clone();
        }
    }
    let id = match i.properties.get(&"Attributes".into()) {
        Some(Variant::Attributes(a)) => match a.get("GateId") {
            Some(Variant::String(s)) => s.clone(),
            Some(Variant::BinaryString(b)) => String::from_utf8_lossy(b.as_ref()).into_owned(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    outside.links.iter().find(|l| l.instance == id && l.property == "Generator").map(|l| l.target.rsplit('.').next().unwrap_or("").to_string()).unwrap_or_else(|| "?".into())
}

fn folder(dom: &WeakDom, path: &str, nth: usize) -> Option<Ref> {
    let m = find_path(dom, path).get(nth).copied()?;
    dom.get_by_ref(m)?.children().iter().copied().find(|c| dom.get_by_ref(*c).is_some_and(|c| c.class == "GeneratedFolder"))
}

#[derive(Default)]
struct Diff {
    missing: Vec<String>,
    extra: Vec<String>,
    props: Vec<String>,
}
impl Diff {
    fn clean(&self) -> bool {
        self.missing.is_empty() && self.extra.is_empty() && self.props.is_empty()
    }
}

fn default_of(class: &str, prop: &str) -> Option<Variant> {
    let db = rbx_reflection_database::get().ok()?;
    let mut c = db.classes.get(class);
    while let Some(d) = c {
        if let Some(v) = d.default_properties.get(prop) {
            return Some(v.clone());
        }
        c = d.superclass.and_then(|s| db.classes.get(s));
    }
    None
}

fn fmt(dom: &WeakDom, v: &Variant) -> String {
    match v {
        Variant::Ref(r) => dom.get_by_ref(*r).map(|i| i.name.clone()).unwrap_or_else(|| "nil".into()),
        Variant::Vector3(a) => format!("{},{},{}", a.x, a.y, a.z),
        Variant::Color3(a) => format!("{},{},{}", byte(a.r), byte(a.g), byte(a.b)),
        Variant::Color3uint8(a) => format!("{},{},{}", a.r, a.g, a.b),
        Variant::Enum(e) => e.to_u32().to_string(),
        Variant::Float32(f) => f.to_string(),
        Variant::Bool(b) => b.to_string(),
        o => format!("{o:?}"),
    }
}

fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.001).floor() as u8
}

fn compare(ours: &WeakDom, a: Ref, theirs: &WeakDom, b: Ref, path: &str, d: &mut Diff) {
    let kids = |dom: &WeakDom, r: Ref| {
        let mut seen: HashMap<String, usize> = HashMap::new();
        dom.get_by_ref(r)
            .map(|i| i.children().to_vec())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| {
                let i = dom.get_by_ref(c)?;
                let n = seen.entry(i.name.clone()).or_default();
                *n += 1;
                Some((format!("{}#{}", i.name, n), c))
            })
            .collect::<Vec<_>>()
    };
    let (ka, kb) = (kids(ours, a), kids(theirs, b));
    let ma: HashMap<_, _> = ka.iter().cloned().collect();
    let mb: HashMap<_, _> = kb.iter().cloned().collect();
    for (n, _) in &ka {
        if !mb.contains_key(n) {
            d.extra.push(format!("{path}/{n}"));
        }
    }
    for (n, rb) in &kb {
        let Some(ra) = ma.get(n) else {
            d.missing.push(format!("{path}/{n}"));
            continue;
        };
        let (ia, ib) = (ours.get_by_ref(*ra).unwrap(), theirs.get_by_ref(*rb).unwrap());
        if ia.class != ib.class {
            d.props.push(format!("{path}/{n} class {} vs {}", ia.class, ib.class));
        }
        let get = |i: &Instance, p: &str| i.properties.get(&p.into()).cloned().or_else(|| default_of(&i.class, p));
        if is_part(&ib.class) {
            for p in PROPS {
                let (va, vb) = (get(ia, p), get(ib, p));
                let ok = match (&va, &vb) {
                    (Some(Variant::Vector3(x)), Some(Variant::Vector3(y))) => ((x.x - y.x).powi(2) + (x.y - y.y).powi(2) + (x.z - y.z).powi(2)).sqrt() < 1e-3,
                    (Some(x), Some(y)) => fmt(ours, x) == fmt(theirs, y),
                    (None, None) => true,
                    _ => false,
                };
                if !ok {
                    d.props.push(format!("{path}/{n}.{p} {:?} vs {:?}", va.map(|v| fmt(ours, &v)), vb.map(|v| fmt(theirs, &v))));
                }
            }
            if let (Some(Variant::CFrame(x)), Some(Variant::CFrame(y))) = (get(ia, "CFrame"), get(ib, "CFrame")) {
                let p = ((x.position.x - y.position.x).powi(2) + (x.position.y - y.position.y).powi(2) + (x.position.z - y.position.z).powi(2)).sqrt();
                let (m, k) = (x.orientation, y.orientation);
                let rot = [m.x.x - k.x.x, m.x.y - k.x.y, m.x.z - k.x.z, m.y.x - k.y.x, m.y.y - k.y.y, m.y.z - k.y.z, m.z.x - k.z.x, m.z.y - k.z.y, m.z.z - k.z.z].iter().fold(0f32, |a, v| a.max(v.abs()));
                if p > 2e-3 || rot > 2e-3 {
                    d.props.push(format!("{path}/{n}.CFrame off {p} rot {rot}"));
                }
            }
        }
        for (pa, pb) in [("Part0", "Part0Internal"), ("Part1", "Part1Internal"), ("Attachment0", "Attachment0")] {
            let g = |i: &Instance, dom: &WeakDom| {
                [pa, pb].iter().find_map(|p| match i.properties.get(&(*p).into()) {
                    Some(Variant::Ref(r)) if r.is_some() => Some(dom.get_by_ref(*r).map(|i| i.name.clone()).unwrap_or("DANGLING".into())),
                    _ => None,
                })
            };
            let (x, y) = (g(ia, ours), g(ib, theirs));
            if x != y {
                d.props.push(format!("{path}/{n}.{pa} {x:?} vs {y:?}"));
            }
        }
        compare(ours, *ra, theirs, *rb, &format!("{path}/{n}"), d);
    }
}

fn is_part(class: &str) -> bool {
    let Ok(db) = rbx_reflection_database::get() else { return false };
    let mut c = Some(class);
    while let Some(n) = c {
        if n == "BasePart" {
            return true;
        }
        c = db.classes.get(n).and_then(|d| d.superclass);
    }
    false
}


//! `--info` on real Studio files: the W0 spike blobs gate's own tests read
//! (`tests/fixtures/world`, Studio 0.749, Test Gate copies; read here, never changed), and the
//! exit codes and JSON of the real `gate-view` binary (no GPU: `--info` never opens an
//! adapter, and a GUI-subsystem exe with piped output shows no window).

use std::path::PathBuf;
use std::process::Command;

use gate_view::cli::parse;
use gate_view::shots;
use rbx_dom_weak::WeakDom;
use serde_json::Value;

fn w0_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/world")
}

fn w0_blobs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(w0_dir()).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "rbxm")).collect();
    v.sort();
    assert!(v.len() >= 15, "W0 fixtures missing in {}", w0_dir().display());
    v
}

fn info(path: &std::path::Path) -> Value {
    let args = parse(["gate-view", path.to_str().unwrap(), "--info", "--json"], None).unwrap();
    shots::run(&args).unwrap_or_else(|e| panic!("{}: {}", path.display(), e.message))
}

/// Counted straight from rbx_binary and the reflection database, not through the scene.
fn independent_counts(bytes: &[u8]) -> (u64, u64) {
    let dom: WeakDom = rbx_binary::from_reader(bytes).unwrap();
    let db = rbx_reflection_database::get().unwrap();
    let is_part = |class: &str| db.classes.get(class).is_some_and(|c| db.superclasses_iter(c).any(|s| s.name == "BasePart"));
    let (mut n, mut parts) = (0, 0);
    let mut stack: Vec<_> = dom.root().children().to_vec();
    while let Some(r) = stack.pop() {
        let i = dom.get_by_ref(r).unwrap();
        n += 1;
        if is_part(i.class.as_str()) && i.class != "Terrain" {
            parts += 1;
        }
        stack.extend_from_slice(i.children());
    }
    (n, parts)
}

#[test]
fn info_json_on_w0_studio_blobs() {
    let mut seen_mesh = false;
    let mut seen_union = false;
    for p in w0_blobs() {
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        let v = info(&p);
        let (n, parts) = independent_counts(&std::fs::read(&p).unwrap());
        let c = &v["counts"];
        let get = |k: &str| c[k].as_u64().unwrap_or_else(|| panic!("{name}: counts.{k} in {c}"));
        assert_eq!(v["kind"], "model", "{name}");
        assert_eq!(get("instances"), n, "{name}");
        assert_eq!(get("parts"), parts, "{name}");
        assert_eq!(get("drawn") + get("approximated") + get("notDrawn"), get("instances"), "{name}: {c}");
        let listed = v["approximated"].as_array().unwrap();
        assert!(listed.len() <= 50, "{name}");
        let totals: u64 = v["approximatedTotals"].as_object().unwrap().values().map(|x| x.as_u64().unwrap()).sum();
        assert_eq!(totals, get("approximated"), "{name}: totals count every approximation");
        assert_eq!(listed.len() as u64, get("approximated").min(50), "{name}");
        let not_drawn: u64 = v["notDrawnTotals"].as_object().unwrap().values().map(|x| x.as_u64().unwrap()).sum();
        assert_eq!(not_drawn, get("notDrawn"), "{name}");
        assert_eq!((v["shots"].clone(), v["adapter"].clone()), (Value::Array(vec![]), Value::Null), "{name}");
        if get("drawn") + get("approximated") > 0 {
            let b = &v["bounds"];
            for k in 0..3 {
                let (lo, hi, sz) = (b["min"][k].as_f64().unwrap(), b["max"][k].as_f64().unwrap(), b["size"][k].as_f64().unwrap());
                assert!(lo <= hi && ((hi - lo) - sz).abs() < 1e-3, "{name}: bounds {b}");
            }
        }
        // What W0 recorded about these blobs: s18_base is the 54-instance Harbor model.
        if name == "s18_base.rbxm" {
            assert_eq!(get("instances"), 54);
            assert_eq!(v["approximatedTotals"], serde_json::json!({}), "{name}: plain parts only");
        }
        if name.starts_with("s3_mesh") {
            assert!(v["approximatedTotals"]["meshAsBox"].as_u64().unwrap_or(0) >= 1, "{name}: {}", v["approximatedTotals"]);
            seen_mesh = true;
        }
        if name == "s3_union.rbxm" {
            assert_eq!(v["approximatedTotals"], serde_json::json!({}), "{name}: drawn from the mesh Studio put in the file");
            assert!(get("drawn") >= 1, "{name}");
            seen_union = true;
        }
        // Studio's own files decode whole: nothing skipped.
        assert_eq!(v["warnings"], serde_json::json!([]), "{name}");
    }
    assert!(seen_mesh && seen_union);
}

fn exe(args: &[&str]) -> (i32, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_gate-view")).args(args).env("GATE_VIEW_NO_ASSOC_CHECK", "1").env("GATE_VIEW_ASSETS_DIR", std::env::temp_dir().join("gate-view-no-assets")).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{args:?}: stdout isn't one JSON object ({e}): {text:?}"));
    (out.status.code().unwrap(), v)
}

/// The binary: exit 0 with the report, 1 with `{error, exitCode}` for a file it can't read,
/// 2 for a usage error, each one JSON object on stdout under `--json`.
#[test]
fn info_exit_codes_and_json_from_the_binary() {
    let good = w0_dir().join("s18_base.rbxm");
    let (code, v) = exe(&[good.to_str().unwrap(), "--info", "--json"]);
    assert_eq!((code, v["exitCode"].as_i64()), (0, Some(0)), "{v}");
    assert_eq!(v["counts"]["instances"], 54);

    let missing = w0_dir().join("no-such-file.rbxm");
    let (code, v) = exe(&[missing.to_str().unwrap(), "--info", "--json"]);
    assert_eq!((code, v["exitCode"].as_i64()), (1, Some(1)), "{v}");
    assert!(v["error"].as_str().unwrap().contains("can't read"), "{v}");

    // Not a Roblox file at all (a JSON sidecar next to the blobs).
    let (code, v) = exe(&[w0_dir().join("s2_ops.json").to_str().unwrap(), "--info", "--json"]);
    assert_eq!((code, v["exitCode"].as_i64()), (1, Some(1)), "{v}");

    let (code, v) = exe(&[good.to_str().unwrap(), "--info", "--camera", "top", "--json"]);
    assert_eq!((code, v["exitCode"].as_i64()), (2, Some(2)), "{v}");
    assert!(v["error"].as_str().unwrap().contains("--camera works only with --shot"), "{v}");
}

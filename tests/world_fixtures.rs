//! World units read from the real W0 spike blobs (Studio 0.749, Test Gate copies): hashes,
//! the text dump, id inheritance and value encoders.

use gate::world::ids::{assign, base_nodes, ScanNode};
use gate::world::rbxm::unpacked_hash;
use gate::world::text::dump;
use gate::world::tree::Tree;
use gate::world::value::{decode, encode, settable};
use rbx_dom_weak::types::Variant;
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/world")
}

fn blobs() -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "rbxm"))
        .map(|e| (e.file_name().to_string_lossy().to_string(), std::fs::read(e.path()).unwrap()))
        .collect();
    out.sort();
    assert!(out.len() >= 15, "fixtures missing");
    out
}

fn tree(name: &str) -> Tree {
    Tree::read(&std::fs::read(dir().join(name)).unwrap()).unwrap()
}

#[test]
fn the_hash_ignores_packing() {
    let (packed, stored) = (std::fs::read(dir().join("b2.rbxm")).unwrap(), std::fs::read(dir().join("b2raw.rbxm")).unwrap());
    assert_ne!(packed, stored, "b2raw is b2 with chunks stored uncompressed");
    assert_eq!(unpacked_hash(&packed).unwrap(), unpacked_hash(&stored).unwrap());
    assert!(unpacked_hash(&packed).unwrap().starts_with("7af76c17"), "the hash W0's rbxm.py gave");
    assert_ne!(unpacked_hash(&packed).unwrap(), unpacked_hash(&std::fs::read(dir().join("b1.rbxm")).unwrap()).unwrap());
}

#[test]
fn every_studio_blob_reads_fully_and_dumps_as_text() {
    for (name, b) in blobs() {
        let t = Tree::read(&b).unwrap_or_else(|e| panic!("{name}: {e}"));
        // every PROP chunk of what Studio wrote is decoded: nothing falls back to bytes
        assert!(t.opaque.is_empty(), "{name}: opaque {:?}", t.opaque.iter().map(|o| format!("{}.{}", o.class, o.prop)).collect::<Vec<_>>());
        let text = dump(&t);
        assert!(text.starts_with("# gate world unit"), "{name}");
        assert_eq!(text.lines().filter(|l| l.contains("  [")).count(), t.nodes.len(), "{name}: one header line per instance");
        assert!(!text.contains("<binary") || name.starts_with("s3_") || text.contains("SerializedOverrides = <binary"), "{name}: raw binary in the dump");
    }
    let t = dump(&tree("s18_base.rbxm"));
    assert!(t.contains("Harbor  [Model]  id id000000001\n  @GateUnit = \"spike\""), "{t}");
    assert!(t.contains("  PrimaryPart = ref Harbor.P0 (id000000002)"), "{t}");
}

/// W-S1 step 8: a 54-instance model rebuilt by a script (no ids) inherits every id by ordinal,
/// and the result is the base again.
#[test]
fn a_rebuilt_unit_inherits_all_its_ids_by_ordinal() {
    let base = tree("s18_base.rbxm");
    assert_eq!(base.nodes.len(), 54);
    let scan: Vec<ScanNode> = base.nodes.iter().map(|n| ScanNode { name: n.name.clone(), class: n.class.clone(), gid: None, parent: n.parent.map(|p| p as i64).unwrap_or(-1) }).collect();
    let mut k = 0;
    let a = assign(&scan, &base_nodes(&base), &mut || {
        k += 1;
        format!("fresh{k}")
    });
    assert!(a.refused.is_empty());
    assert_eq!(a.set.len(), 54);
    for (i, g) in &a.set {
        assert_eq!(Some(g.as_str()), base.nodes[*i].gid.as_deref(), "{}", base.path(*i));
    }
    // what Studio wrote after the ordinal pull (s18_ord) is base again, byte for byte
    let ord = std::fs::read(dir().join("s18_ord.rbxm")).unwrap();
    assert_eq!(unpacked_hash(&ord).unwrap(), base.hash);
}

/// Every settable value in the blobs survives encode -> JSON -> decode exactly.
#[test]
fn values_round_trip_through_the_plugins_encoding() {
    let mut checked = 0;
    for (name, b) in blobs() {
        let t = Tree::read(&b).unwrap();
        for n in &t.nodes {
            for (prop, v) in &n.props {
                let Some(e) = settable(&n.class, prop) else { continue };
                if matches!(v, Variant::Ref(_)) {
                    continue;
                }
                let e = e.or_else(|| gate::world::text::enum_of(&n.class, prop));
                let Some(tv) = encode(v, &t, e) else { continue };
                let wire: serde_json::Value = serde_json::from_str(&tv.to_string()).unwrap();
                let back = decode(&wire, Some(v), &|_| None).unwrap_or_else(|| panic!("{name} {}.{prop}: {wire}", n.class));
                let same = match (&back, v) {
                    (Variant::Float32(a), Variant::Float32(b)) => a.to_bits() == b.to_bits(),
                    // the cached face is the engine's, filled in when Studio loads the font
                    (Variant::Font(a), Variant::Font(b)) => (&a.family, a.weight, a.style) == (&b.family, b.weight, b.style),
                    _ => &back == v,
                };
                assert!(same, "{name} {}.{prop}: {v:?} -> {wire} -> {back:?}", n.class);
                checked += 1;
            }
        }
    }
    assert!(checked > 1000, "only {checked} values checked");
}

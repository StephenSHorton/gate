//! Reading model and place files (design section 1, `<file>`): the format comes from the
//! header (`<roblox!` binary, `<roblox` XML), never the extension; model vs place from the
//! root's children (services or not). Two things have no header: gate's terrain boxes
//! (`.vox`) and world folders, read by `world.rs`. Read-only: nothing here ever writes a file.
//!
//! Properties the decoders can't read are skipped by them and reported only through `log`;
//! [`load_bytes`] collects those into [`Loaded::warnings`] instead of failing the file.

use std::cell::RefCell;
use std::path::Path;
use std::sync::Once;

use rbx_dom_weak::WeakDom;
use serde::Serialize;

use crate::world;

/// How the file was encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Binary,
    Xml,
}

/// A model (any instances), a place (services at the root) or a gate project's world folder.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Model,
    Place,
    World,
}

/// A decoded file. The `dom`'s root is rbx-dom's own placeholder; the file's roots are its
/// children.
pub struct Loaded {
    pub dom: WeakDom,
    pub format: Format,
    pub kind: Kind,
    /// Properties or chunks the decoder skipped, one line each (never a failure).
    pub warnings: Vec<String>,
}

/// Why a file couldn't be read at all. The message says what to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadError(pub String);

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LoadError {}

/// Reads and decodes a file, a terrain box (`.vox`) or a world folder (`world.rs`).
pub fn load_path(path: &Path) -> Result<Loaded, LoadError> {
    if path.is_dir() {
        return world::load(path);
    }
    let no = |e: std::io::Error| LoadError(format!("can't read {}: {e}", path.display()));
    let vox = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("vox"));
    if vox {
        // Another program's can be any size: not read to find that out.
        let len = std::fs::metadata(path).map_err(no)?.len();
        if len != crate::terrain::VOX_LEN as u64 {
            return Err(LoadError(format!("{}: {}", path.display(), world::not_a_box(len))));
        }
    }
    let bytes = std::fs::read(path).map_err(no)?;
    let loaded = if vox { world::load_vox(path, &bytes) } else { load_bytes(&bytes) };
    let mut loaded = loaded.map_err(|e| LoadError(format!("{}: {}", path.display(), e.0)))?;
    if !vox {
        world::colors_beside(path, &mut loaded);
    }
    Ok(loaded)
}

/// The format from the first bytes, or None when it's no Roblox file.
pub fn sniff(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(b"<roblox!") {
        return Some(Format::Binary);
    }
    let trim = |r: &[u8]| r.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(r.len());
    let rest = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let mut rest = &rest[trim(rest)..];
    // One XML declaration (`<?xml version="1.0" encoding="utf-8"?>`) may come first.
    if rest.starts_with(b"<?xml") {
        let end = rest.windows(2).position(|w| w == b"?>")?;
        rest = &rest[end + 2..];
        rest = &rest[trim(rest)..];
    }
    match rest.strip_prefix(b"<roblox") {
        Some(after) if after.first().is_some_and(|b| b.is_ascii_whitespace() || *b == b'>') => Some(Format::Xml),
        _ => None,
    }
}

/// The most a file may unpack to.
pub(crate) const UNPACKED: usize = 2 << 30;
/// The most the paths of a file's instances may come to: a scene holds them, and a chain of
/// parents, or one long name, can make them grow far past the file.
pub(crate) const PATHS: usize = 256 << 20;

/// Decodes a file's bytes.
pub fn load_bytes(bytes: &[u8]) -> Result<Loaded, LoadError> {
    load_bytes_within(bytes, UNPACKED)
}

/// [`load_bytes`], for a file that may unpack to `most` bytes.
pub fn load_bytes_within(bytes: &[u8], most: usize) -> Result<Loaded, LoadError> {
    load_counted(bytes, most).map(|l| l.0)
}

/// [`load_bytes_within`], and about how many bytes it unpacked to.
pub(crate) fn load_counted(bytes: &[u8], most: usize) -> Result<(Loaded, usize), LoadError> {
    let format = sniff(bytes).ok_or_else(|| {
        LoadError("not a Roblox model or place file (no `<roblox!` or `<roblox` header); open a .rbxm, .rbxmx, .rbxl or .rbxlx, or a gate project's world folder".into())
    })?;
    let read = || match format {
        Format::Binary => crate::counts::check(bytes, most).and_then(|n| crate::filemesh::guarded(|| rbx_binary::from_reader(bytes).map(|d| (d, n)).map_err(|e| e.to_string()))),
        Format::Xml => {
            // Keep properties newer than rbx_xml's database rather than dropping them silently.
            let opts = rbx_xml::DecodeOptions::new().property_behavior(rbx_xml::DecodePropertyBehavior::ReadUnknown);
            let fits = if bytes.len() > most { Err(crate::counts::TOO_MUCH.to_string()) } else { Ok(()) };
            fits.and_then(|_| crate::counts::check_xml(bytes)).and_then(|_| crate::filemesh::guarded(|| rbx_xml::from_reader(bytes, opts).map(|d| (d, bytes.len())).map_err(|e| e.to_string())))
        }
    };
    let (dom, warnings) = match format {
        Format::Binary => collect_warnings(read),
        // Its decoder calls itself for each level of the tree: a thread of its own, with room
        // for the deepest `check_xml` lets by.
        Format::Xml => std::thread::scope(|s| {
            let run = std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(s, || collect_warnings(read));
            run.ok().and_then(|t| t.join().ok()).unwrap_or_else(|| (Err("the reader failed on it".into()), vec![]))
        }),
    };
    let what = match format {
        Format::Binary => "binary",
        Format::Xml => "XML",
    };
    let dom = dom.and_then(|d| if paths_fit(&d.0, PATHS) { Ok(d) } else { Err("its instances are nested too deep, or their names are too long".into()) });
    let (dom, unpacked) = dom.map_err(|e| LoadError(format!("can't decode this {what} file: {e}; check it opens in Studio")))?;
    let kind = kind_of(&dom);
    Ok((Loaded { dom, format, kind, warnings }, unpacked))
}

/// Whether the dot paths of all instances come to at most `most` bytes.
pub(crate) fn paths_fit(dom: &WeakDom, most: usize) -> bool {
    let (mut left, mut stack) = (most, vec![(dom.root(), 0)]);
    while let Some((inst, length)) = stack.pop() {
        for c in inst.children().iter().filter_map(|r| dom.get_by_ref(*r)) {
            let length = length + 1 + c.name.len();
            let Some(rest) = left.checked_sub(length) else { return false };
            left = rest;
            stack.push((c, length));
        }
    }
    true
}

/// Place when any root is a service (by the reflection database's `Service` tag).
pub fn kind_of(dom: &WeakDom) -> Kind {
    let db = rbx_reflection_database::get().ok();
    let place = dom.root().children().iter().filter_map(|r| dom.get_by_ref(*r)).any(|inst| {
        inst.class == "Workspace"
            || db
                .and_then(|db| db.classes.get(inst.class.as_str()))
                .is_some_and(|c| c.tags.contains(&rbx_reflection::ClassTag::Service))
    });
    if place {
        Kind::Place
    } else {
        Kind::Model
    }
}

// The decoders log what they skip (`log::warn!`). A process-wide logger hands each record to
// the thread that is loading, so parallel loads (and parallel tests) keep their own lines.

thread_local! {
    static SINK: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

struct Collector;

impl log::Log for Collector {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn
    }
    fn log(&self, r: &log::Record) {
        if r.level() <= log::Level::Warn {
            SINK.with(|s| {
                if let Some(v) = s.borrow_mut().as_mut() {
                    v.push(r.args().to_string());
                }
            });
        }
    }
    fn flush(&self) {}
}

static COLLECTOR: Collector = Collector;
static INSTALL: Once = Once::new();

fn collect_warnings<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    INSTALL.call_once(|| {
        // Another logger already set (a host binary): warnings then just aren't collected.
        if log::set_logger(&COLLECTOR).is_ok() {
            log::set_max_level(log::LevelFilter::Warn);
        }
    });
    SINK.with(|s| *s.borrow_mut() = Some(Vec::new()));
    let out = f();
    let lines = SINK.with(|s| s.borrow_mut().take()).unwrap_or_default();
    (out, lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::InstanceBuilder;

    fn binary(classes: &[&str]) -> Vec<u8> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let refs: Vec<_> = classes.iter().map(|c| dom.insert(root, InstanceBuilder::new(*c).with_name(*c))).collect();
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &refs).unwrap();
        out
    }

    #[test]
    fn load_sniffs_header_not_extension() {
        assert_eq!(sniff(b"<roblox!\x89\xff"), Some(Format::Binary));
        assert_eq!(sniff(b"\xEF\xBB\xBF  \n<roblox version=\"4\">"), Some(Format::Xml));
        assert_eq!(sniff(b"<roblox>"), Some(Format::Xml));
        assert_eq!(sniff(b"<robloxian>"), None);
        assert_eq!(sniff(b"PK\x03\x04"), None);
        let err = load_bytes(b"hello").err().unwrap();
        assert!(err.0.contains("not a Roblox model or place file"), "{err}");
    }

    #[test]
    fn load_xml_with_declaration_first() {
        let decl = b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n";
        assert_eq!(sniff(b"<?xml version=\"1.0\"?><roblox version=\"4\">"), Some(Format::Xml));
        assert_eq!(sniff(b"\xEF\xBB\xBF<?xml version=\"1.0\"?>\r\n  <roblox>"), Some(Format::Xml));
        assert_eq!(sniff(b"<?xml version=\"1.0\"?><html>"), None);
        assert_eq!(sniff(b"<?xml version=\"1.0\""), None, "an unclosed declaration");
        let mut bytes = decl.to_vec();
        bytes.extend_from_slice(br#"<roblox version="4"><Item class="Part" referent="RBX0"><Properties>
            <string name="Name">P</string></Properties></Item></roblox>"#);
        let l = load_bytes(&bytes).unwrap();
        assert_eq!((l.format, l.kind), (Format::Xml, Kind::Model));
        assert_eq!(l.dom.get_by_ref(l.dom.root().children()[0]).unwrap().name, "P");
    }

    #[test]
    fn load_model_vs_place_from_roots() {
        let model = load_bytes(&binary(&["Model", "Part"])).unwrap();
        assert_eq!((model.format, model.kind), (Format::Binary, Kind::Model));
        let place = load_bytes(&binary(&["Workspace", "Lighting", "ReplicatedStorage"])).unwrap();
        assert_eq!(place.kind, Kind::Place);
        // A Folder named like a service is still a model.
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let f = dom.insert(root, InstanceBuilder::new("Folder").with_name("Workspace"));
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, &[f]).unwrap();
        assert_eq!(load_bytes(&out).unwrap().kind, Kind::Model);
        // XML the same way.
        let mut xml = vec![];
        let place_dom = load_bytes(&binary(&["Workspace"])).unwrap().dom;
        rbx_xml::to_writer_default(&mut xml, &place_dom, place_dom.root().children()).unwrap();
        let x = load_bytes(&xml).unwrap();
        assert_eq!((x.format, x.kind), (Format::Xml, Kind::Place));
    }

    #[test]
    fn load_truncated_file_is_an_error_not_a_panic() {
        let b = binary(&["Model"]);
        let err = load_bytes(&b[..b.len() / 2]).err().unwrap();
        assert!(err.0.contains("can't decode this binary file"), "{err}");
    }

    #[test]
    fn load_counts_the_file_cannot_hold_are_refused_first() {
        let good = binary(&["Model", "Part"]);
        assert!(load_bytes(&good).is_ok());
        let put = |at: usize, v: u32| {
            let mut b = good.clone();
            b[at..at + 4].copy_from_slice(&v.to_le_bytes());
            load_bytes(&b).err().map(|e| e.0).unwrap_or_default()
        };
        // Classes, instances, then the first chunk's packed and unpacked sizes.
        for at in [16, 20, 36, 40] {
            for v in [0x00ff_ffff, 0x7fff_ffff, u32::MAX] {
                let e = put(at, v);
                assert!(e.contains("names more") || e.contains("unpacks to more") || e.contains("can't decode"), "{at} {v}: {e}");
            }
        }
        assert!(load_bytes_within(&good, 100).err().unwrap().0.contains("unpacks to more"));
    }

    /// A chain of parents whose paths would come to gigabytes.
    #[test]
    fn load_refuses_paths_that_outgrow_the_file() {
        let chain = |n: usize| {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let top = dom.insert(dom.root_ref(), InstanceBuilder::new("Folder"));
            (0..n).fold(top, |at, _| dom.insert(at, InstanceBuilder::new("Folder")));
            let mut out = vec![];
            rbx_binary::to_writer(&mut out, &dom, &[top]).unwrap();
            out
        };
        assert!(load_bytes(&chain(2000)).is_ok());
        assert!(load_bytes(&chain(20_000)).err().unwrap().0.contains("nested too deep"));
    }

    #[test]
    fn load_decoder_log_warnings_are_collected_per_thread() {
        let ((), lines) = collect_warnings(|| {
            log::warn!("skipped Part.Foo");
            log::info!("not a warning");
        });
        assert_eq!(lines, vec!["skipped Part.Foo".to_string()]);
        // Outside a load nothing is kept, and another thread's load keeps its own lines.
        log::warn!("stray");
        let other = std::thread::spawn(|| collect_warnings(|| log::warn!("other thread")).1).join().unwrap();
        assert_eq!(other, vec!["other thread".to_string()]);
        assert!(collect_warnings(|| ()).1.is_empty());
    }

    #[test]
    fn load_unknown_xml_value_type_is_a_warning_not_a_failure() {
        // A value element of a type rbx_xml doesn't know: the property is skipped, the file
        // loads, and the decoder's line becomes a warning.
        let xml = br#"<roblox version="4"><Item class="Part" referent="RBX0"><Properties>
            <string name="Name">P</string>
            <QuantumFlux name="Flux"><A>1</A></QuantumFlux>
        </Properties></Item></roblox>"#;
        let l = load_bytes(xml).unwrap();
        let p = l.dom.get_by_ref(l.dom.root().children()[0]).unwrap();
        assert_eq!(p.name, "P");
        assert_eq!(l.warnings.len(), 1, "{:?}", l.warnings);
        assert!(l.warnings[0].contains("QuantumFlux") && l.warnings[0].contains("Part.Flux"), "{:?}", l.warnings);
    }

    #[test]
    fn load_unknown_xml_property_is_kept_and_no_failure() {
        let xml = br#"<roblox version="4"><Item class="Part" referent="RBX0"><Properties>
            <string name="Name">P</string>
            <float name="SomePropertyFromTheFuture">2</float>
            <Vector3 name="size"><X>2</X><Y>3</Y><Z>4</Z></Vector3>
        </Properties></Item></roblox>"#;
        let l = load_bytes(xml).unwrap();
        assert_eq!(l.kind, Kind::Model);
        let p = l.dom.get_by_ref(l.dom.root().children()[0]).unwrap();
        assert_eq!(p.name, "P");
        assert!(p.properties.contains_key(&rbx_dom_weak::ustr("Size")), "{:?}", p.properties.keys().collect::<Vec<_>>());
    }
}

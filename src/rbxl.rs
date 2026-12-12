//! The copy marker in a binary place file, written as a minimal targeted edit.
//!
//! Spike S2 (docs/design/place-copies.md) found that a read + write through `rbx_binary` is not
//! faithful: it drops properties of types it doesn't know (`Terrain.VoxelGridAssetContentMap`),
//! rewrites `Tags` from SharedString to String, renumbers SharedStrings and re-encodes CFrames.
//! So gate never round-trips a place through rbx-dom. It walks the file's chunks, carries every
//! one verbatim, and changes exactly one: the `ServerStorage` `AttributesSerialize` property
//! chunk (or adds that chunk when the file has none). Only that attribute blob goes through
//! `rbx_types::Attributes`.
//!
//! Binary format: a 32-byte header (`<roblox!`, signature, version 0, class and instance
//! counts, reserved), then chunks `[name:4][compressed:u32][len:u32][reserved:u32][data]` up
//! to `END\0`. Data is raw when `compressed` is 0, else a zstd frame or an LZ4 block.

use rbx_types::{Attributes, Variant};

/// `ServerStorage` attribute holding the copy id. Its presence is what makes a file a copy.
pub const ATTR_ID: &str = "GateCopy";
/// `ServerStorage` attribute holding the shared place the copy was made from (a number).
pub const ATTR_SOURCE: &str = "GateCopySourcePlace";

const MAGIC: &[u8] = b"<roblox!\x89\xff\x0d\x0a\x1a\x0a";
const HEADER: usize = 32;
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
/// Property type id of `String` (`AttributesSerialize` is one).
const TYPE_STRING: u8 = 0x01;
/// Property type id of `Bool` (`LoadStringEnabled`).
const TYPE_BOOL: u8 = 0x02;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    pub id: String,
    pub source_place: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Compression {
    None,
    Lz4,
    Zstd,
}

/// One chunk: where its bytes lie in the file, and its payload unpacked (only for the chunks
/// gate reads: INST and PROP).
struct Chunk {
    name: [u8; 4],
    start: usize,
    end: usize,
    compression: Compression,
}

fn u32_at(b: &[u8], i: usize) -> Result<u32, String> {
    b.get(i..i + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| "the place file ends in the middle of a chunk".to_string())
}

fn chunks(b: &[u8]) -> Result<Vec<Chunk>, String> {
    if !b.starts_with(MAGIC) || b.len() < HEADER {
        return Err(if b.starts_with(b"<roblox") {
            "the place file is XML (.rbxlx), not binary; gate marks binary .rbxl files only".to_string()
        } else {
            "not a Roblox binary place file (it doesn't start with <roblox!)".to_string()
        });
    }
    let mut out = vec![];
    let mut i = HEADER;
    loop {
        if i + 16 > b.len() {
            return Err("the place file has no END chunk (truncated?)".into());
        }
        let name: [u8; 4] = b[i..i + 4].try_into().unwrap();
        let clen = u32_at(b, i + 4)? as usize;
        let len = u32_at(b, i + 8)? as usize;
        let size = if clen == 0 { len } else { clen };
        let end = i + 16 + size;
        if end > b.len() {
            return Err(format!("chunk {} runs past the end of the file (truncated?)", String::from_utf8_lossy(&name)));
        }
        let compression = if clen == 0 {
            Compression::None
        } else if b[i + 16..].starts_with(&ZSTD_MAGIC) {
            Compression::Zstd
        } else {
            Compression::Lz4
        };
        out.push(Chunk { name, start: i, end, compression });
        i = end;
        if &name == b"END\0" {
            return Ok(out);
        }
    }
}

fn payload(b: &[u8], c: &Chunk) -> Result<Vec<u8>, String> {
    let len = u32_at(b, c.start + 8)? as usize;
    let data = &b[c.start + 16..c.end];
    let what = String::from_utf8_lossy(&c.name).to_string();
    match c.compression {
        Compression::None => Ok(data.to_vec()),
        Compression::Zstd => zstd::decode_all(data).map_err(|e| format!("chunk {what} didn't unpack (zstd): {e}")),
        Compression::Lz4 => lz4_flex::block::decompress(data, len).map_err(|e| format!("chunk {what} didn't unpack (lz4): {e}")),
    }
}

fn encode_chunk(name: &[u8; 4], data: &[u8], compression: Compression) -> Result<Vec<u8>, String> {
    let packed = match compression {
        Compression::None => None,
        Compression::Lz4 => Some(lz4_flex::block::compress(data)),
        Compression::Zstd => Some(zstd::encode_all(data, 3).map_err(|e| format!("zstd: {e}"))?),
    };
    let mut out = Vec::with_capacity(16 + data.len());
    out.extend_from_slice(name);
    out.extend_from_slice(&(packed.as_ref().map_or(0, Vec::len) as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(packed.as_deref().unwrap_or(data));
    Ok(out)
}

fn read_string(d: &[u8], i: &mut usize) -> Result<String, String> {
    let n = u32_at(d, *i)? as usize;
    let s = d.get(*i + 4..*i + 4 + n).ok_or("a name runs past its chunk")?;
    *i += 4 + n;
    Ok(String::from_utf8_lossy(s).into_owned())
}

/// Where `ServerStorage` and its attributes are in the file.
struct Found {
    class_id: u32,
    /// Index into the chunk list, and the attribute blob, when the chunk exists.
    attributes: Option<(usize, Vec<u8>)>,
}

/// The class id of the place's one `service`.
fn find_service(b: &[u8], list: &[Chunk], service: &str) -> Result<Option<u32>, String> {
    for c in list.iter().filter(|c| &c.name == b"INST") {
        let d = payload(b, c)?;
        let mut i = 4;
        if read_string(&d, &mut i)? == service {
            let count = u32_at(&d, i + 1)?;
            if count != 1 {
                return Err(format!("the place file has {count} {service} instances; a place has exactly one"));
            }
            return Ok(Some(u32_at(&d, 0)?));
        }
    }
    Ok(None)
}

fn find_server_storage(b: &[u8], list: &[Chunk]) -> Result<Option<Found>, String> {
    let Some(class_id) = find_service(b, list, "ServerStorage")? else { return Ok(None) };
    for (n, c) in list.iter().enumerate().filter(|(_, c)| &c.name == b"PROP") {
        let d = payload(b, c)?;
        if u32_at(&d, 0)? != class_id {
            continue;
        }
        let mut i = 4;
        if read_string(&d, &mut i)? != "AttributesSerialize" {
            continue;
        }
        if d.get(i) != Some(&TYPE_STRING) {
            return Err("ServerStorage.AttributesSerialize isn't a string property in this file; gate doesn't know this format".into());
        }
        i += 1;
        let blob = d.get(i + 4..i + 4 + u32_at(&d, i)? as usize).ok_or("ServerStorage.AttributesSerialize runs past its chunk")?;
        return Ok(Some(Found { class_id, attributes: Some((n, blob.to_vec())) }));
    }
    Ok(Some(Found { class_id, attributes: None }))
}

fn attributes(blob: &[u8]) -> Result<Attributes, String> {
    if blob.is_empty() {
        return Ok(Attributes::new());
    }
    Attributes::from_reader(blob).map_err(|e| format!("ServerStorage's attributes didn't parse ({e}); gate leaves the file alone"))
}

/// The marker in a place file, if it has one.
pub fn read_marker(b: &[u8]) -> Result<Option<Marker>, String> {
    let list = chunks(b)?;
    let Some(Found { attributes: Some((_, blob)), .. }) = find_server_storage(b, &list)? else { return Ok(None) };
    let attrs = attributes(&blob)?;
    // rbx_types reads attribute strings back as BinaryString
    let id = match attrs.get(ATTR_ID) {
        Some(Variant::String(s)) => s.clone(),
        Some(Variant::BinaryString(b)) => String::from_utf8_lossy(b.as_ref()).into_owned(),
        _ => return Ok(None),
    };
    let source_place = match attrs.get(ATTR_SOURCE) {
        Some(Variant::Float64(n)) => *n as u64,
        Some(Variant::Float32(n)) => *n as u64,
        Some(Variant::Int64(n)) => *n as u64,
        Some(Variant::Int32(n)) => *n as u64,
        _ => 0,
    };
    Ok(Some(Marker { id, source_place }))
}

/// `b` with the marker set (replacing any earlier one) and every other byte of the file kept:
/// all chunks but ServerStorage's `AttributesSerialize` are copied verbatim, and ServerStorage's
/// other attributes stay.
pub fn set_marker(b: &[u8], m: &Marker) -> Result<Vec<u8>, String> {
    let list = chunks(b)?;
    let found = find_server_storage(b, &list)?.ok_or(
        "the place file has no ServerStorage, so it can't carry the copy marker. Open the place in Studio once (Team Create saves it with one) and try again",
    )?;
    let (replace, blob) = match &found.attributes {
        Some((n, blob)) => (Some(*n), blob.as_slice()),
        None => (None, &[][..]),
    };
    let mut attrs = attributes(blob)?;
    attrs.insert(ATTR_ID.into(), Variant::String(m.id.clone()));
    // place ids are < 2^53, exact as a double (what a Luau number is)
    attrs.insert(ATTR_SOURCE.into(), Variant::Float64(m.source_place as f64));
    let mut new_blob = vec![];
    attrs.to_writer(&mut new_blob).map_err(|e| format!("writing ServerStorage's attributes: {e}"))?;

    let mut data = found.class_id.to_le_bytes().to_vec();
    let name = "AttributesSerialize";
    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
    data.extend_from_slice(name.as_bytes());
    data.push(TYPE_STRING);
    data.extend_from_slice(&(new_blob.len() as u32).to_le_bytes());
    data.extend_from_slice(&new_blob);
    with_prop(b, &list, replace, &data)
}

/// `b` with `ServerScriptService.LoadStringEnabled` on (`gate copy new --tests`), and every
/// other chunk kept verbatim, as [`set_marker`] does. Jest loads modules with `loadstring`,
/// which a place allows only with this property, and no script or plugin can set it.
pub fn set_load_string(b: &[u8]) -> Result<Vec<u8>, String> {
    let list = chunks(b)?;
    let class_id = find_service(b, &list, "ServerScriptService")?.ok_or("the place file has no ServerScriptService, so loadstring can't be turned on in it")?;
    let mut data = class_id.to_le_bytes().to_vec();
    let name = "LoadStringEnabled";
    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
    data.extend_from_slice(name.as_bytes());
    data.push(TYPE_BOOL);
    let mut replace = None;
    for (n, c) in list.iter().enumerate().filter(|(_, c)| &c.name == b"PROP") {
        let d = payload(b, c)?;
        if d.starts_with(&data[..data.len() - 1]) {
            if !d.starts_with(&data) || d.len() != data.len() + 1 {
                return Err("ServerScriptService.LoadStringEnabled isn't one true or false in this file; gate doesn't know this format".into());
            }
            replace = Some(n);
            break;
        }
    }
    data.push(1);
    with_prop(b, &list, replace, &data)
}

/// `b` with the PROP chunk payload `data` in place of chunk `replace`, or added when None;
/// every other chunk is copied verbatim.
fn with_prop(b: &[u8], list: &[Chunk], replace: Option<usize>, data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(b.len() + data.len() + 16);
    out.extend_from_slice(&b[..HEADER]);
    match replace {
        Some(n) => {
            for (k, c) in list.iter().enumerate() {
                if k == n {
                    out.extend(encode_chunk(b"PROP", data, c.compression)?);
                } else {
                    out.extend_from_slice(&b[c.start..c.end]);
                }
            }
        }
        None => {
            // A new PROP chunk goes right before PRNT (after every INST), packed like the
            // file's other chunks.
            let compression = list.iter().find(|c| &c.name == b"PROP").map_or(Compression::Zstd, |c| c.compression);
            let at = list.iter().position(|c| &c.name == b"PRNT" || &c.name == b"END\0").unwrap_or(list.len() - 1);
            for (k, c) in list.iter().enumerate() {
                if k == at {
                    out.extend(encode_chunk(b"PROP", data, compression)?);
                }
                out.extend_from_slice(&b[c.start..c.end]);
            }
        }
    }
    // whatever followed END (nothing, in files Roblox writes) is kept too
    out.extend_from_slice(&b[list.last().map_or(b.len(), |c| c.end)..]);
    Ok(out)
}

/// A chunk's name and its unpacked payload.
pub type Unpacked = ([u8; 4], Vec<u8>);

/// The file's 32-byte header and every chunk unpacked, in file order: `(name, payload)`. For
/// `world` (unit files are rbxm, the same chunk format).
pub fn unpacked_chunks(b: &[u8]) -> Result<(Vec<u8>, Vec<Unpacked>), String> {
    let list = chunks(b)?;
    let mut out = Vec::with_capacity(list.len());
    for c in &list {
        out.push((c.name, payload(b, c)?));
    }
    Ok((b[..HEADER].to_vec(), out))
}

/// The file's chunks as (name, raw bytes), for tests and diagnostics.
pub fn raw_chunks(b: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    Ok(chunks(b)?.iter().map(|c| (String::from_utf8_lossy(&c.name).into_owned(), b[c.start..c.end].to_vec())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    fn place(with_attr: bool) -> Vec<u8> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let mut ss = InstanceBuilder::new("ServerStorage").with_name("ServerStorage");
        if with_attr {
            let mut a = Attributes::new();
            a.insert("Keep".into(), Variant::String("me".into()));
            ss = ss.with_property("Attributes", a);
        }
        let ss = dom.insert(root, ss);
        dom.insert(ss, InstanceBuilder::new("Folder").with_name("Stuff"));
        dom.insert(root, InstanceBuilder::new("Workspace").with_name("Workspace"));
        let mut out = vec![];
        let kids = dom.root().children().to_vec();
        rbx_binary::to_writer(&mut out, &dom, &kids).unwrap();
        out
    }

    fn ss_attrs(b: &[u8]) -> Attributes {
        let dom = rbx_binary::from_reader(b).unwrap();
        let ss = dom.root().children().iter().map(|r| dom.get_by_ref(*r).unwrap()).find(|i| i.class == "ServerStorage").unwrap();
        match ss.properties.get(&"Attributes".into()) {
            Some(Variant::Attributes(a)) => a.clone(),
            _ => Attributes::new(),
        }
    }

    #[test]
    fn marks_a_file_with_and_without_attributes() {
        for with in [true, false] {
            let base = place(with);
            let m = Marker { id: "boxes-7".into(), source_place: 96587548194166 };
            let out = set_marker(&base, &m).unwrap();
            assert_eq!(read_marker(&out).unwrap(), Some(m.clone()));
            let a = ss_attrs(&out);
            assert_eq!(a.get(ATTR_ID), Some(&Variant::BinaryString(b"boxes-7".to_vec().into())));
            assert_eq!(a.get(ATTR_SOURCE), Some(&Variant::Float64(96587548194166.0)));
            assert_eq!(a.get("Keep").is_some(), with);
            // re-marking replaces, doesn't stack
            let m2 = Marker { id: "other".into(), source_place: 1 };
            let again = set_marker(&out, &m2).unwrap();
            assert_eq!(read_marker(&again).unwrap(), Some(m2));
            assert_eq!(raw_chunks(&again).unwrap().len(), raw_chunks(&out).unwrap().len());
        }
    }

    /// `gate copy new --tests`: only `LoadStringEnabled` changes, whether the file says off or
    /// doesn't say.
    #[test]
    fn load_string_is_turned_on_and_nothing_else_changes() {
        let on = |b: &[u8]| {
            let dom = rbx_binary::from_reader(b).unwrap();
            let s = dom.root().children().iter().map(|r| dom.get_by_ref(*r).unwrap()).find(|i| i.class == "ServerScriptService").unwrap();
            s.properties.get(&"LoadStringEnabled".into()).cloned()
        };
        for said in [Some(false), Some(true), None] {
            let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
            let root = dom.root_ref();
            let mut sss = InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService");
            if let Some(v) = said {
                sss = sss.with_property("LoadStringEnabled", v);
            }
            dom.insert(root, sss);
            dom.insert(root, InstanceBuilder::new("ServerStorage").with_name("ServerStorage"));
            let mut base = vec![];
            rbx_binary::to_writer(&mut base, &dom, dom.root().children()).unwrap();
            let out = set_load_string(&base).unwrap();
            assert_eq!(on(&out), Some(Variant::Bool(true)), "{said:?}");
            let rest = |b: &[u8]| {
                let mut c = unpacked_chunks(b).unwrap().1;
                c.retain(|(_, d)| !d.windows(17).any(|w| w == b"LoadStringEnabled"));
                c
            };
            assert_eq!(rest(&out), rest(&base), "{said:?}");
        }
        assert!(set_load_string(&place(true)).unwrap_err().contains("no ServerScriptService"));
    }

    #[test]
    fn unmarked_file_has_no_marker() {
        assert_eq!(read_marker(&place(true)).unwrap(), None);
        assert_eq!(read_marker(&place(false)).unwrap(), None);
    }

    #[test]
    fn refuses_what_it_cant_mark() {
        assert!(set_marker(b"<roblox xmlns:xmime", &Marker { id: "a".into(), source_place: 1 }).unwrap_err().contains("XML"));
        assert!(set_marker(b"hello", &Marker { id: "a".into(), source_place: 1 }).is_err());
        let base = place(false);
        assert!(set_marker(&base[..base.len() - 20], &Marker { id: "a".into(), source_place: 1 }).is_err());
        // no ServerStorage
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        dom.insert(root, InstanceBuilder::new("Workspace"));
        let mut out = vec![];
        rbx_binary::to_writer(&mut out, &dom, dom.root().children()).unwrap();
        assert!(set_marker(&out, &Marker { id: "a".into(), source_place: 1 }).unwrap_err().contains("no ServerStorage"));
    }
}

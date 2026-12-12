//! The rbxm chunk walk: what `world` reads of a unit file besides the decoded tree.
//!
//! **Hash** (design 3.3, W-S1): sha256 over the 32-byte header, then for every chunk in file
//! order its 4-byte name, its unpacked length (u32, little-endian) and its unpacked payload.
//! LZ4, zstd and stored chunks of the same payload hash alike, so a Studio update that changes
//! the compressor doesn't count as a change. (Same definition as the W0 spike's `rbxm.py`.)

use sha2::{Digest, Sha256};

const MAGIC: &[u8] = b"<roblox!\x89\xff\x0d\x0a\x1a\x0a";

/// One `PROP` chunk: its class and property as serialized, its type byte and a hash of its
/// payload (the values of every instance of that class, in the file's order).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropChunk {
    pub class: String,
    pub prop: String,
    pub ty: u8,
    pub sha: String,
}

/// The `PROP` type byte of a `Content` property (`MeshPart.MeshContent`, `TextureContent`, ...).
pub const CONTENT_TYPE: u8 = 0x22;

/// What a `Content` value's source kind byte says: `0` None and `1` Uri (an asset id or URL)
/// travel to another Studio; `2` Object (an `EditableMesh`/`EditableImage` the place holds in
/// memory) and anything newer (Opaque: a `CreateDataModelContentAsync` handle) don't (design
/// world.md 10). rbx_binary decodes 0-2 only and fails the whole file on any other.
pub fn content_kind_name(kind: i32) -> &'static str {
    match kind {
        0 => "None",
        1 => "Uri",
        2 => "Object",
        _ => "Opaque",
    }
}

/// One `Content` value in a unit file whose kind isn't None or Uri: content that isn't an
/// uploaded asset (see [`content_kind_name`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalContent {
    /// The instance's path from the file's top instance, dot-joined (`Harbor.Crane.Hook`).
    pub path: String,
    pub class: String,
    /// The property as serialized (`MeshContent`).
    pub prop: String,
    /// The raw kind (2 Object, 3 and up Opaque).
    pub kind: i32,
}

/// A unit file's header and unpacked chunks.
pub struct Chunks {
    header: Vec<u8>,
    chunks: Vec<([u8; 4], Vec<u8>)>,
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// Reads an rbxm (or rbxl) file's chunks.
pub fn read(b: &[u8]) -> Result<Chunks, String> {
    if !b.starts_with(MAGIC) {
        return Err(if b.starts_with(b"<roblox") {
            "an XML model (.rbxmx); world units are binary rbxm as Studio's SerializeInstancesAsync writes them".into()
        } else {
            "not a Roblox binary model (it doesn't start with <roblox!)".into()
        });
    }
    let (header, chunks) = crate::rbxl::unpacked_chunks(b)?;
    Ok(Chunks { header, chunks })
}

/// The unit hash (see the module doc) of the file `b`.
pub fn unpacked_hash(b: &[u8]) -> Result<String, String> {
    Ok(read(b)?.hash())
}

fn u32_at(d: &[u8], i: usize) -> Option<u32> {
    d.get(i..i + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}

fn string_at(d: &[u8], i: usize) -> Option<(String, usize)> {
    let n = u32_at(d, i)? as usize;
    let s = d.get(i + 4..i + 4 + n)?;
    Some((String::from_utf8_lossy(s).into_owned(), i + 4 + n))
}

/// A `PROP` chunk's class id, property name and the offset of its type byte.
fn prop_head(p: &[u8]) -> Option<(u32, String, usize)> {
    let id = u32_at(p, 0)?;
    let (prop, at) = string_at(p, 4)?;
    p.get(at)?;
    Some((id, prop, at))
}

fn prop_type(p: &[u8]) -> Option<u8> {
    prop_head(p).and_then(|(_, _, at)| p.get(at).copied())
}

/// `n` interleaved, zigzag-rotated i32s (the rbx binary format's integer arrays).
fn interleaved_i32(d: &[u8], n: usize) -> Option<Vec<i32>> {
    let d = d.get(..4 * n)?;
    Some((0..n).map(|i| {
        let u = u32::from_be_bytes([d[i], d[n + i], d[2 * n + i], d[3 * n + i]]);
        ((u >> 1) as i32) ^ -((u & 1) as i32)
    }).collect())
}

/// `n` referents: interleaved i32 deltas, summed.
fn referents(d: &[u8], n: usize) -> Option<Vec<i32>> {
    let mut acc = 0i32;
    Some(interleaved_i32(d, n)?.into_iter().map(|v| {
        acc = acc.wrapping_add(v);
        acc
    }).collect())
}

impl Chunks {
    pub fn hash(&self) -> String {
        let mut h = Sha256::new();
        h.update(&self.header);
        for (name, payload) in &self.chunks {
            h.update(name);
            h.update((payload.len() as u32).to_le_bytes());
            h.update(payload);
        }
        hex(&h.finalize())
    }

    /// Class id -> class name, from the `INST` chunks.
    fn classes(&self) -> std::collections::BTreeMap<u32, String> {
        let mut out = std::collections::BTreeMap::new();
        for (name, p) in &self.chunks {
            if name == b"INST" {
                if let (Some(id), Some((class, _))) = (u32_at(p, 0), string_at(p, 4)) {
                    out.insert(id, class);
                }
            }
        }
        out
    }

    /// Every `PROP` chunk, in file order.
    pub fn props(&self) -> Result<Vec<PropChunk>, String> {
        let classes = self.classes();
        let mut out = vec![];
        for (name, p) in &self.chunks {
            if name != b"PROP" {
                continue;
            }
            let bad = || "a PROP chunk is cut short".to_string();
            let id = u32_at(p, 0).ok_or_else(bad)?;
            let (prop, at) = string_at(p, 4).ok_or_else(bad)?;
            let ty = *p.get(at).ok_or_else(bad)?;
            let class = classes.get(&id).cloned().ok_or_else(|| format!("a PROP chunk names class id {id}, which no INST chunk declares"))?;
            out.push(PropChunk { class, prop, ty, sha: sha256_hex(&p[at..]) });
        }
        Ok(out)
    }

    /// `INST` chunks: class id -> (class name, referents in the file's order).
    fn instances(&self) -> Result<std::collections::BTreeMap<u32, (String, Vec<i32>)>, String> {
        let mut out = std::collections::BTreeMap::new();
        for (name, p) in &self.chunks {
            if name != b"INST" {
                continue;
            }
            let bad = || "an INST chunk is cut short".to_string();
            let id = u32_at(p, 0).ok_or_else(bad)?;
            let (class, at) = string_at(p, 4).ok_or_else(bad)?;
            let n = u32_at(p, at + 1).ok_or_else(bad)? as usize;
            let refs = referents(p.get(at + 5..).ok_or_else(bad)?, n).ok_or_else(bad)?;
            out.insert(id, (class, refs));
        }
        Ok(out)
    }

    /// Every `Content` value whose kind isn't None or Uri ([`LocalContent`]), in file order.
    /// Read from the raw `PROP` chunks: rbx_binary turns an Object whose target isn't in the
    /// file into None and refuses any newer kind, so its decoded tree can't tell.
    pub fn local_content(&self) -> Result<Vec<LocalContent>, String> {
        let insts = self.instances()?;
        if !self.chunks.iter().any(|(name, p)| name == b"PROP" && prop_type(p) == Some(CONTENT_TYPE)) {
            return Ok(vec![]);
        }
        // names and parents, for the paths
        let mut names: std::collections::HashMap<i32, String> = std::collections::HashMap::new();
        let mut parents: std::collections::HashMap<i32, i32> = std::collections::HashMap::new();
        for (name, p) in &self.chunks {
            if name == b"PROP" {
                let Some((id, prop, at)) = prop_head(p) else { continue };
                if prop != "Name" || p.get(at) != Some(&0x01) {
                    continue;
                }
                let Some((_, refs)) = insts.get(&id) else { continue };
                let mut i = at + 1;
                for r in refs {
                    let Some((s, next)) = string_at(p, i) else { break };
                    names.insert(*r, s);
                    i = next;
                }
            } else if name == b"PRNT" {
                let n = u32_at(p, 1).unwrap_or(0) as usize;
                if let (Some(kids), Some(ps)) = (referents(p.get(5..).unwrap_or(&[]), n), p.get(5 + 4 * n..).and_then(|rest| referents(rest, n))) {
                    for (k, pa) in kids.into_iter().zip(ps) {
                        parents.insert(k, pa);
                    }
                }
            }
        }
        let classes: std::collections::HashMap<i32, &str> = insts.values().flat_map(|(c, refs)| refs.iter().map(move |r| (*r, c.as_str()))).collect();
        // inside what Studio generates from its parent (`tree::DERIVED`): every Studio makes it
        // again, so it needs no upload (and `gate world assets` finds nothing there)
        let derived = |r: i32| {
            let mut at = r;
            for _ in 0..10_000 {
                let Some(&p) = parents.get(&at).filter(|p| **p >= 0) else { return false };
                if let (Some(pc), Some(c)) = (classes.get(&p), classes.get(&at)) {
                    if super::tree::derived_root(pc, c) {
                        return true;
                    }
                }
                at = p;
            }
            false
        };
        let path = |r: i32| {
            let mut parts = vec![];
            let mut at = Some(r);
            let mut guard = 0;
            while let Some(x) = at.filter(|x| *x >= 0) {
                parts.push(names.get(&x).cloned().unwrap_or_else(|| "?".into()));
                at = parents.get(&x).copied();
                guard += 1;
                if guard > 10_000 {
                    break;
                }
            }
            parts.reverse();
            parts.join(".")
        };
        let mut out = vec![];
        for (name, p) in &self.chunks {
            if name != b"PROP" || prop_type(p) != Some(CONTENT_TYPE) {
                continue;
            }
            let bad = || "a Content PROP chunk is cut short".to_string();
            let (id, prop, at) = prop_head(p).ok_or_else(bad)?;
            let (class, refs) = insts.get(&id).ok_or_else(|| format!("a PROP chunk names class id {id}, which no INST chunk declares"))?;
            let kinds = interleaved_i32(p.get(at + 1..).ok_or_else(bad)?, refs.len()).ok_or_else(bad)?;
            for (r, k) in refs.iter().zip(kinds) {
                if k != 0 && k != 1 && !derived(*r) {
                    out.push(LocalContent { path: path(*r), class: class.clone(), prop: prop.clone(), kind: k });
                }
            }
        }
        Ok(out)
    }

    /// The file with every `Content` value of a kind other than None or Uri written as None,
    /// chunks stored unpacked; `None` when there is no such value. rbx_binary 3.0.1 fails a file
    /// on Opaque and panics on an Object entry the chunk's object list doesn't hold. **Only for decoding a
    /// unit to diff it** (`Tree::read`, which keeps the real chunk as compared-by-bytes): gate
    /// never writes this anywhere, the bytes in git and sent to Studio stay Studio's.
    pub fn decodable(&self) -> Option<Vec<u8>> {
        let counts: std::collections::BTreeMap<u32, usize> = self.instances().ok()?.into_iter().map(|(id, (_, refs))| (id, refs.len())).collect();
        let mut changed = false;
        let mut chunks = self.chunks.clone();
        for (name, p) in chunks.iter_mut() {
            if name != b"PROP" || prop_type(p) != Some(CONTENT_TYPE) {
                continue;
            }
            let Some((id, _, at)) = prop_head(p) else { continue };
            let n = counts.get(&id).copied().unwrap_or(0);
            let Some(kinds) = p.get(at + 1..).and_then(|d| interleaved_i32(d, n)) else { continue };
            for (i, k) in kinds.into_iter().enumerate() {
                if k != 0 && k != 1 {
                    for b in 0..4 {
                        p[at + 1 + b * n + i] = 0;
                    }
                    changed = true;
                }
            }
        }
        changed.then(|| Chunks { header: self.header.clone(), chunks }.repacked_stored())
    }

    /// The file with the `index`-th instance (file order) of `class` given `Content` kind `kind`
    /// on `prop`, chunks stored unpacked. **Tests only** (gate never writes an rbxm): rbx_binary
    /// can't write Opaque content, so tests make it from a file holding None there.
    #[doc(hidden)]
    pub fn with_content_kind_for_tests(&self, class: &str, prop: &str, index: usize, kind: i32) -> Vec<u8> {
        let insts = self.instances().unwrap();
        let mut chunks = self.chunks.clone();
        for (name, p) in chunks.iter_mut() {
            if name != b"PROP" || prop_type(p) != Some(CONTENT_TYPE) {
                continue;
            }
            let (id, pr, at) = prop_head(p).unwrap();
            let (c, refs) = &insts[&id];
            if c != class || pr != prop {
                continue;
            }
            let n = refs.len();
            let v = ((kind << 1) ^ (kind >> 31)) as u32;
            for (b, byte) in v.to_be_bytes().into_iter().enumerate() {
                p[at + 1 + b * n + index] = byte;
            }
        }
        Chunks { header: self.header.clone(), chunks }.repacked_stored()
    }

    /// The file again with every chunk stored unpacked (tests: Studio reads that form too).
    pub fn repacked_stored(&self) -> Vec<u8> {
        let mut out = self.header.clone();
        for (name, payload) in &self.chunks {
            out.extend_from_slice(name);
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(payload);
        }
        out
    }
}

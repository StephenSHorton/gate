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

//! Downloaded assets on disk, `~/.gate/assets` (design section 4.6):
//!
//! - `files/<first two>/<hash>`: the bytes, named by their BLAKE3 hash and checked against it
//!   when read.
//! - `index/<asset id>.json`: which file an asset is, or that Roblox refused it and until when
//!   not to ask again. One small file an asset, so viewers running at once never rewrite each
//!   other's entries and need no lock.
//!
//! Every file is written beside its place and renamed into it. Nothing here holds a download
//! address or a credential. [`Cache::trim`] keeps the folder under its limit, least recently
//! used first. It is safe to delete the folder.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::assets::Missing;

/// How much the folder may hold.
pub const LIMIT: u64 = 1 << 30;

/// How long a refusal is believed: an asset can be shared, or made, later.
const REFUSED_FOR: Duration = Duration::from_secs(6 * 3600);
/// A file used longer ago than this is marked as used again when read.
const MARK_AFTER: Duration = Duration::from_secs(24 * 3600);
/// A half-written file this old belongs to no one.
const LEFTOVER: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone)]
pub struct Cache {
    dir: PathBuf,
}

/// An asset's index entry.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    /// Roblox's number for the asset's type and its version, as the download said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asset_type: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refused: Option<Missing>,
    /// Unix seconds: when it was fetched or refused.
    at: u64,
}

/// What the download said about an asset, kept in the index.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Facts {
    pub asset_type: Option<u32>,
    pub version: Option<u64>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn is_hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Cache {
    /// Nothing is made until something is stored.
    pub fn new(dir: PathBuf) -> Cache {
        Cache { dir }
    }

    /// `GATE_VIEW_ASSETS_DIR`, else `~/.gate/assets`.
    pub fn default_dir() -> Option<PathBuf> {
        match std::env::var_os("GATE_VIEW_ASSETS_DIR").filter(|d| !d.is_empty()) {
            Some(d) => Some(d.into()),
            None => gate_auth::gate_dir().map(|d| d.join("assets")),
        }
    }

    fn file(&self, hash: &str) -> PathBuf {
        self.dir.join("files").join(&hash[..2]).join(hash)
    }

    fn entry(&self, id: u64) -> PathBuf {
        self.dir.join("index").join(format!("{id}.json"))
    }

    /// A damaged or foreign entry counts as none.
    fn read_entry(&self, id: u64) -> Option<Entry> {
        serde_json::from_slice(&std::fs::read(self.entry(id)).ok()?).ok()
    }

    /// The asset's bytes, or why they aren't here.
    pub fn get(&self, id: u64) -> Result<Vec<u8>, Missing> {
        let entry = self.read_entry(id).ok_or(Missing::NotCached)?;
        if let Some(why) = refused(&entry) {
            return Err(why);
        }
        let hash = entry.file.filter(|h| is_hash(h)).ok_or(Missing::NotCached)?;
        let path = self.file(&hash);
        let bytes = std::fs::read(&path).map_err(|_| Missing::NotCached)?;
        if blake3::hash(&bytes).to_hex().as_str() != hash {
            let _ = std::fs::remove_file(&path);
            return Err(Missing::NotCached);
        }
        let used = path.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if used.is_some_and(|t| t > MARK_AFTER) {
            let _ = std::fs::File::options().write(true).open(&path).and_then(|f| f.set_modified(SystemTime::now()));
        }
        Ok(bytes)
    }

    pub fn store(&self, id: u64, bytes: &[u8], facts: Facts) -> std::io::Result<()> {
        let hash = blake3::hash(bytes).to_hex().to_string();
        let path = self.file(&hash);
        if path.metadata().is_ok_and(|m| m.len() == bytes.len() as u64) {
            let _ = std::fs::File::options().write(true).open(&path).and_then(|f| f.set_modified(SystemTime::now()));
        } else {
            self.write(&path, bytes)?;
        }
        self.write_entry(id, &Entry { file: Some(hash), asset_type: facts.asset_type, version: facts.version, refused: None, at: now() })
    }

    /// Remembers that Roblox won't give out an asset, so it isn't asked again for a while.
    pub fn refuse(&self, id: u64, why: Missing) -> std::io::Result<()> {
        self.write_entry(id, &Entry { file: None, asset_type: None, version: None, refused: Some(why), at: now() })
    }

    fn write_entry(&self, id: u64, e: &Entry) -> std::io::Result<()> {
        self.write(&self.entry(id), &serde_json::to_vec(e)?)
    }

    /// A reader sees the old file or the whole new one.
    fn write(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        static NTH: AtomicU32 = AtomicU32::new(0);
        let dir = path.parent().unwrap_or(&self.dir);
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{}-{}.tmp", std::process::id(), NTH.fetch_add(1, Ordering::Relaxed)));
        let done = std::fs::File::create(&tmp).and_then(|mut f| f.write_all(bytes)).and_then(|_| std::fs::rename(&tmp, path));
        if let Err(e) = done {
            let _ = std::fs::remove_file(&tmp);
            // Windows refuses to replace a file another viewer has open: theirs is the same.
            return match std::fs::read(path) {
                Ok(b) if b == bytes => Ok(()),
                _ => Err(e),
            };
        }
        Ok(())
    }

    /// Deletes the least recently used files until they are a fifth under `limit`, when they are
    /// over it, then the entries that named them. Another viewer may be doing the same: a file
    /// that is gone already is fine.
    pub fn trim(&self, limit: u64) {
        let list = |d: PathBuf| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path());
        let (files, index) = (self.dir.join("files"), self.dir.join("index"));
        let mut kept: Vec<(SystemTime, u64, PathBuf)> = vec![];
        for path in list(files).flat_map(list).chain(list(index.clone())) {
            let Some((used, len)) = path.metadata().ok().and_then(|m| Some((m.modified().ok()?, m.len()))) else { continue };
            if path.extension().is_some_and(|e| e == "tmp") {
                if used.elapsed().is_ok_and(|a| a > LEFTOVER) {
                    let _ = std::fs::remove_file(&path);
                }
            } else if path.extension().is_none() {
                kept.push((used, len, path));
            }
        }
        let mut total: u64 = kept.iter().map(|f| f.1).sum();
        if total <= limit {
            return;
        }
        kept.sort();
        for (_, len, path) in kept {
            if total <= limit / 5 * 4 {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total -= len;
            }
        }
        for path in list(index) {
            let id = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse().ok());
            if let Some(e) = id.and_then(|id| self.read_entry(id)) {
                let gone = match &e.file {
                    Some(h) => !is_hash(h) || !self.file(h).exists(),
                    None => refused(&e).is_none(),
                };
                if gone {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
}

/// The refusal, while it is still believed.
fn refused(e: &Entry) -> Option<Missing> {
    let age = now().checked_sub(e.at)?;
    e.refused.filter(|_| age < REFUSED_FOR.as_secs())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-view-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn set_age(path: &Path, secs: u64) {
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(secs)).unwrap();
    }

    #[test]
    fn cache_keeps_bytes_by_content_and_checks_them() {
        let d = temp("content");
        let c = Cache::new(d.clone());
        assert_eq!(c.get(7), Err(Missing::NotCached));
        assert!(!d.exists(), "looking makes nothing");
        c.store(7, b"same", Facts { asset_type: Some(4), version: Some(1) }).unwrap();
        c.store(8, b"same", Facts::default()).unwrap();
        assert_eq!((c.get(7).unwrap(), c.get(8).unwrap()), (b"same".to_vec(), b"same".to_vec()));
        let files = || std::fs::read_dir(d.join("files")).unwrap().flatten().flat_map(|e| std::fs::read_dir(e.path()).unwrap().flatten()).map(|e| e.path()).collect::<Vec<_>>();
        assert_eq!(files().len(), 1, "two assets, one file");
        let entry = std::fs::read_to_string(d.join("index/7.json")).unwrap();
        assert!(entry.contains("\"assetType\":4") && entry.contains("\"version\":1"), "{entry}");
        // A damaged file is dropped, and fetched again.
        std::fs::write(&files()[0], b"sane").unwrap();
        assert_eq!(c.get(7), Err(Missing::NotCached));
        assert!(files().is_empty());
        c.store(7, b"same", Facts::default()).unwrap();
        assert_eq!(c.get(8).unwrap(), b"same");
        // A damaged entry, and one that points outside the folder, are no entries.
        for bad in ["{", "", r#"{"file":"../../../x","at":1}"#, r#"{"file":"ab","at":1}"#, "[]"] {
            std::fs::write(d.join("index/7.json"), bad).unwrap();
            assert_eq!(c.get(7), Err(Missing::NotCached), "{bad}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cache_believes_a_refusal_for_a_while() {
        let d = temp("refused");
        let c = Cache::new(d.clone());
        c.refuse(5, Missing::NoAccess).unwrap();
        assert_eq!(c.get(5), Err(Missing::NoAccess));
        for at in [now() - REFUSED_FOR.as_secs() - 1, now() + 1000] {
            std::fs::write(d.join("index/5.json"), format!(r#"{{"refused":"noAccess","at":{at}}}"#)).unwrap();
            assert_eq!(c.get(5), Err(Missing::NotCached));
        }
        c.store(5, b"x", Facts::default()).unwrap();
        assert_eq!(c.get(5).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cache_trims_what_was_used_longest_ago() {
        let d = temp("trim");
        let c = Cache::new(d.clone());
        let file = |id: u64| c.file(blake3::hash(&vec![id as u8; 1000]).to_hex().as_str());
        for id in 0..10u64 {
            c.store(id, &vec![id as u8; 1000], Facts::default()).unwrap();
            // Asset 0 is the oldest; the index entries stay young.
            set_age(&file(id), 10 * 24 * 3600 - id * 3600);
        }
        // Read again: used today.
        c.get(0).unwrap();
        c.trim(1 << 20);
        assert!((0..10).all(|id| c.get(id).is_ok()), "under the limit nothing goes");
        for id in 1..10 {
            set_age(&file(id), 9 * 24 * 3600 - id * 3600);
        }
        let _ = std::fs::write(d.join("index/1-1.tmp"), b"half").map(|_| set_age(&d.join("index/1-1.tmp"), 7200));
        c.trim(8000);
        let left: Vec<u64> = (0..10).filter(|id| c.get(*id).is_ok()).collect();
        assert_eq!(left, [0, 5, 6, 7, 8, 9], "the limit is 8 of them, trimmed to 6.4");
        assert!(!d.join("index/1.json").exists() && d.join("index/0.json").exists());
        assert!(!d.join("index/1-1.tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Viewers at once: whole files only, whoever wins.
    #[test]
    fn cache_is_safe_with_many_writers_and_readers() {
        let d = temp("many");
        std::thread::scope(|s| {
            for t in 0..8u64 {
                let d = d.clone();
                s.spawn(move || {
                    let c = Cache::new(d);
                    for k in 0..40u64 {
                        let id = (k + t) % 10;
                        let bytes = vec![id as u8; 20_000];
                        // Two writers on one entry can refuse each other for a moment on Windows.
                        let _ = c.store(id, &bytes, Facts::default());
                        if let Ok(b) = c.get(id) {
                            assert!(b == bytes);
                        }
                        if k % 10 == 0 {
                            c.trim(100_000);
                        }
                    }
                });
            }
        });
        let c = Cache::new(d.clone());
        for id in 0..10 {
            c.store(id, &vec![id as u8; 20_000], Facts::default()).unwrap();
            assert_eq!(c.get(id).unwrap(), vec![id as u8; 20_000]);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}

//! What a scene needs from Roblox: meshes, images and old unions, by asset id.
//!
//! [`Library`] answers the scene build from what is at hand (the cache, or bytes just fetched),
//! and remembers what it had to say no to ([`Library::wanted`]). Fetching is someone else's
//! job (`fetch.rs`): fetch what is wanted, [`Library::put`] it, build the scene again. So the
//! scene build never waits for the network, and a test hands over bytes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use rbx_dom_weak::types::{Content, ContentType, Variant};
use rbx_dom_weak::Instance;
use serde::{Deserialize, Serialize};

use crate::cache::Cache;
use crate::picture::{Picture, KEEP_SIDE};
use crate::solid::Solid;

/// Why an asset isn't drawn (the JSON's `reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Missing {
    /// Roblox won't give it to this sign-in.
    NoAccess,
    /// Roblox has no such asset, or it is one Roblox doesn't serve.
    NotFound,
    /// Roblox couldn't be reached, or didn't answer in time.
    Offline,
    /// It came, and gate can't read it.
    Unreadable,
    /// Not on this computer, and nothing fetched it.
    NotCached,
}

impl Missing {
    /// A clause for "... isn't drawn: ".
    pub fn text(self) -> &'static str {
        match self {
            Missing::NoAccess => "Roblox doesn't give it to this sign-in",
            Missing::NotFound => "Roblox doesn't have it",
            Missing::Offline => "Roblox couldn't be reached",
            Missing::Unreadable => "gate can't read it",
            Missing::NotCached => "it isn't on this computer",
        }
    }
}

/// What a `Content` property points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Nothing,
    Id(u64),
    /// An address that isn't an asset's: `rbxasset://` files come with Studio.
    Elsewhere,
    /// Made in Studio and never uploaded.
    Object,
}

/// The asset id in an address, in every form real files hold: `rbxassetid://1`,
/// `http(s)://www.roblox.com/asset/?id=1` (one slash or two before `asset`),
/// `https://assetdelivery.roblox.com/v1/asset/?id=1`.
pub fn asset_id(uri: &str) -> Option<u64> {
    let uri = uri.trim().to_ascii_lowercase();
    let digits = if let Some(rest) = uri.strip_prefix("rbxassetid://") {
        rest
    } else {
        let rest = uri.strip_prefix("https://").or_else(|| uri.strip_prefix("http://"))?;
        let (place, query) = rest.split_once('?')?;
        let (host, path) = place.split_once('/')?;
        if !(host == "roblox.com" || host.ends_with(".roblox.com")) || !path.trim_matches('/').ends_with("asset") {
            return None;
        }
        query.split('&').find_map(|p| p.strip_prefix("id="))?
    };
    let digits = digits.trim().trim_end_matches('/');
    digits.bytes().all(|b| b.is_ascii_digit()).then(|| digits.parse().ok()).flatten().filter(|id| *id > 0)
}

/// What the first of `names` that is set points at. Newer files hold a `Content`, older ones a
/// `ContentId` under an older name.
pub fn source(inst: &Instance, names: &[&str]) -> Source {
    let of = |uri: &str| match uri.trim() {
        "" => Source::Nothing,
        u => asset_id(u).map_or(Source::Elsewhere, Source::Id),
    };
    names
        .iter()
        .filter_map(|n| inst.properties.get(&rbx_dom_weak::ustr(n)))
        .map(|v| match v {
            Variant::Content(c) => content(c, of),
            Variant::ContentId(c) => of(c.as_str()),
            Variant::String(s) => of(s),
            _ => Source::Nothing,
        })
        .find(|s| *s != Source::Nothing)
        .unwrap_or(Source::Nothing)
}

fn content(c: &Content, of: impl Fn(&str) -> Source) -> Source {
    match c.value() {
        ContentType::Uri(u) => of(u),
        ContentType::Object(r) if r.is_some() => Source::Object,
        _ => Source::Nothing,
    }
}

/// Where the library's bytes come from.
#[derive(Debug)]
enum Shelf {
    /// `--assets off`.
    Off,
    Cache(Cache),
    /// Only what [`Library::put`] gave it.
    Hand,
}

/// The assets of one file, read once each and shared by every scene built of it.
#[derive(Debug)]
pub struct Library {
    shelf: Shelf,
    inner: Mutex<Inner>,
}

#[derive(Debug)]
struct Inner {
    /// Fetched and not read yet.
    bytes: HashMap<u64, Vec<u8>>,
    meshes: HashMap<(u64, bool), Solid>,
    unions: HashMap<u64, Solid>,
    pictures: HashMap<u64, Arc<Picture>>,
    /// The same images as numbers, not colours ([`Picture::data`]).
    data: HashMap<u64, Arc<Picture>>,
    /// The image each decal asset names.
    images_of: HashMap<u64, u64>,
    missing: BTreeMap<u64, Missing>,
    /// Corners of meshes, and bytes of images, still allowed in memory.
    room: [usize; 2],
}

/// How many of a scene's assets are drawn, and why the others aren't (the JSON's `assets`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tally {
    pub drawn: usize,
    /// Downloaded by this run (whoever fetched fills it in).
    pub fetched: usize,
    pub missing: BTreeMap<Missing, Vec<u64>>,
}

/// Past this many bytes of images, the rest are kept small.
const PICTURE_ROOM: usize = 256 << 20;
const SMALL_SIDE: usize = 64;

impl Default for Library {
    fn default() -> Library {
        Library::off()
    }
}

impl Library {
    fn new(shelf: Shelf) -> Library {
        let inner = Inner {
            bytes: HashMap::new(),
            meshes: HashMap::new(),
            unions: HashMap::new(),
            pictures: HashMap::new(),
            data: HashMap::new(),
            images_of: HashMap::new(),
            missing: BTreeMap::new(),
            room: [9_000_000, PICTURE_ROOM],
        };
        Library { shelf, inner: Mutex::new(inner) }
    }
    /// Draws nothing that isn't in the file.
    pub fn off() -> Library {
        Library::new(Shelf::Off)
    }
    /// From the cache, and what is [`Library::put`].
    pub fn cached(cache: Cache) -> Library {
        Library::new(Shelf::Cache(cache))
    }
    /// Only from what is [`Library::put`].
    pub fn by_hand() -> Library {
        Library::new(Shelf::Hand)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes an asset that was fetched, or why it couldn't be, for the next scene.
    pub fn put(&self, id: u64, got: Result<Vec<u8>, Missing>) {
        let mut i = self.lock();
        match got {
            Ok(b) => {
                i.missing.remove(&id);
                i.bytes.insert(id, b);
            }
            Err(why) => {
                i.missing.insert(id, why);
            }
        }
    }

    /// The cache has this asset now: the next scene looks there again.
    pub fn arrived(&self, id: u64) {
        self.lock().missing.remove(&id);
    }

    /// [`Missing::text`], or that nothing looked.
    pub fn text(&self, why: Missing) -> &'static str {
        match (&self.shelf, why) {
            (Shelf::Off, _) => "assets are off",
            _ => why.text(),
        }
    }

    /// Assets a scene asked for that aren't on this computer: fetching may get them.
    pub fn wanted(&self) -> BTreeSet<u64> {
        match self.shelf {
            Shelf::Off => BTreeSet::new(),
            _ => self.lock().missing.iter().filter(|(_, why)| **why == Missing::NotCached).map(|(id, _)| *id).collect(),
        }
    }

    /// Reads the asset once; `read`'s error becomes [`Missing::Unreadable`].
    fn read<T>(&self, i: &mut Inner, id: u64, read: impl FnOnce(&mut Inner, &[u8]) -> Result<T, Missing>) -> Result<T, Missing> {
        if let Some(why) = i.missing.get(&id) {
            return Err(*why);
        }
        let bytes = match (i.bytes.remove(&id), &self.shelf) {
            (Some(b), _) => Ok(b),
            (None, Shelf::Cache(c)) => c.get(id),
            (None, _) => Err(Missing::NotCached),
        };
        let got = bytes.and_then(|b| read(i, &b));
        if let Err(why) = &got {
            i.missing.insert(id, *why);
        }
        got
    }

    /// A mesh asset, seen from both sides when `double`.
    pub fn mesh(&self, id: u64, double: bool) -> Result<Solid, Missing> {
        let mut i = self.lock();
        if let Some(s) = i.meshes.get(&(id, double)) {
            return Ok(s.clone());
        }
        if !i.meshes.contains_key(&(id, false)) {
            let s = self.read(&mut i, id, |i, b| solid(i, crate::filemesh::read(b)))?;
            i.meshes.insert((id, false), s);
        }
        let one = i.meshes[&(id, false)].clone();
        if !double {
            return Ok(one);
        }
        let both = Solid { mesh: Arc::new(one.mesh.both_sides()), ..one };
        i.meshes.insert((id, true), both.clone());
        Ok(both)
    }

    /// The mesh of an old union, which its file keeps on Roblox.
    pub fn union(&self, id: u64) -> Result<Solid, Missing> {
        let mut i = self.lock();
        if let Some(s) = i.unions.get(&id) {
            return Ok(s.clone());
        }
        let s = self.read(&mut i, id, |i, b| solid(i, crate::filemesh::read_union(b)))?;
        i.unions.insert(id, s.clone());
        Ok(s)
    }

    /// An image, or the image a decal asset names (people use either id): one step, never more.
    pub fn picture(&self, id: u64) -> Result<Arc<Picture>, Missing> {
        let mut i = self.lock();
        if !i.pictures.contains_key(&id) && !i.images_of.contains_key(&id) {
            let image = self.read(&mut i, id, |i, b| match crate::load::sniff(b) {
                None => picture(i, b).map(|p| drop(i.pictures.insert(id, p))),
                Some(_) => {
                    let to = decal_image(b).filter(|to| *to != id).ok_or(Missing::Unreadable)?;
                    i.images_of.insert(id, to);
                    Ok(())
                }
            });
            image?;
        }
        let at = i.images_of.get(&id).copied().unwrap_or(id);
        if !i.pictures.contains_key(&at) {
            let p = self.read(&mut i, at, picture)?;
            i.pictures.insert(at, p);
        }
        Ok(i.pictures[&at].clone())
    }

    /// An image whose numbers aren't colours: a normal, roughness or metalness map.
    pub fn data(&self, id: u64) -> Result<Arc<Picture>, Missing> {
        let seen = self.picture(id)?;
        let mut i = self.lock();
        if let Some(p) = i.data.get(&id) {
            return Ok(p.clone());
        }
        // The colours were made smaller as light; numbers are averaged as they are, so a big map
        // is read again. Where its bytes are gone, the colours' sizes have to do.
        let at = i.images_of.get(&id).copied().unwrap_or(id);
        let l = &seen.levels[0];
        let again = match (l.width.max(l.height), &self.shelf) {
            (KEEP_SIDE | SMALL_SIDE, Shelf::Cache(c)) => c.get(at).ok().and_then(|b| Picture::read(&b, l.width.max(l.height), true).ok()),
            _ => None,
        };
        let p = match again {
            Some(p) => Arc::new(p),
            None => Arc::new(Picture::new(l.width, l.height, l.rgba.clone(), l.width.max(l.height), true).ok_or(Missing::Unreadable)?),
        };
        i.room[1] = i.room[1].saturating_sub(p.bytes());
        i.data.insert(id, p.clone());
        Ok(p)
    }

    /// Of the assets in `used`, how many are drawn, and why the others aren't.
    pub fn tally(&self, used: &BTreeSet<u64>) -> Tally {
        let i = self.lock();
        let mut t = Tally::default();
        let mut named = BTreeSet::new();
        for id in used {
            let at = i.images_of.get(id).unwrap_or(id);
            match i.missing.get(at) {
                Some(why) if named.insert(*at) => t.missing.entry(*why).or_default().push(*at),
                Some(_) => {}
                None => t.drawn += 1,
            }
        }
        t
    }
}

fn solid(i: &mut Inner, read: Result<Solid, String>) -> Result<Solid, Missing> {
    let s = read.map_err(|_| Missing::Unreadable)?;
    i.room[0] = i.room[0].checked_sub(s.mesh.indices.len()).ok_or(Missing::Unreadable)?;
    Ok(s)
}

fn picture(i: &mut Inner, bytes: &[u8]) -> Result<Arc<Picture>, Missing> {
    let side = if i.room[1] == 0 { SMALL_SIDE } else { KEEP_SIDE };
    let p = Picture::read(bytes, side, false).map_err(|_| Missing::Unreadable)?;
    i.room[1] = i.room[1].saturating_sub(p.bytes());
    Ok(Arc::new(p))
}

/// The image a decal asset (a model file holding one `Decal`) names.
fn decal_image(bytes: &[u8]) -> Option<u64> {
    let file = crate::filemesh::guarded(|| crate::load::load_bytes_within(bytes, crate::filemesh::UNPACKED).map_err(|e| e.0)).ok()?;
    let id = file.dom.descendants().filter(|i| i.class == "Decal").find_map(|i| match source(i, DECAL_IMAGE) {
        Source::Id(id) => Some(id),
        _ => None,
    });
    id
}

/// The properties an image, a mesh and a `Decal`'s image are under, newest name first.
pub const MESH: &[&str] = &["MeshContent", "MeshId", "MeshID"];
pub const TEXTURE: &[&str] = &["TextureContent", "TextureID", "TextureId"];
pub const DECAL_IMAGE: &[&str] = &["TextureContent", "Texture", "ColorMapContent", "ColorMap"];
/// A `SurfaceAppearance`'s colour, normal, roughness and metalness maps.
pub const SURFACE: [&[&str]; 4] = [&["ColorMapContent", "ColorMap"], &["NormalMapContent", "NormalMap"], &["RoughnessMapContent", "RoughnessMap"], &["MetalnessMapContent", "MetalnessMap"]];
pub const UNION: &[&str] = &["Content", "AssetId"];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::picture::tests::four_corners;
    use rbx_dom_weak::types::{ContentId, Ref};
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    /// A decal asset as Roblox serves it: a model file whose `Decal` names `image`.
    pub fn decal_file(image: &str) -> Vec<u8> {
        let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(InstanceBuilder::new("Decal").with_property("TextureContent", Content::from(image))));
        let mut out = vec![];
        rbx_xml::to_writer_default(&mut out, &dom, dom.root().children()).unwrap();
        out
    }

    #[test]
    fn assets_ids_in_every_address_form() {
        for (uri, id) in [
            ("rbxassetid://123", Some(123)),
            (" RBXAssetId://123 ", Some(123)),
            ("http://www.roblox.com/asset/?id=123", Some(123)),
            ("https://www.roblox.com//asset/?id=123", Some(123)),
            ("http://www.roblox.com/asset?id=123", Some(123)),
            ("https://assetdelivery.roblox.com/v1/asset/?id=123", Some(123)),
            ("https://assetdelivery.roblox.com/v1/asset?version=2&ID=123", Some(123)),
            ("rbxasset://fonts/head.mesh", None),
            ("rbxassetid://", None),
            ("rbxassetid://0", None),
            ("rbxassetid://12x", None),
            ("rbxassetid://99999999999999999999999", None),
            ("https://example.com/asset/?id=123", None),
            ("https://roblox.com.example.com/asset/?id=123", None),
            ("https://www.roblox.com/library/?id=123", None),
            ("", None),
        ] {
            assert_eq!(asset_id(uri), id, "{uri}");
        }
    }

    #[test]
    fn assets_sources_of_new_and_old_properties() {
        let of = |b: InstanceBuilder| {
            let dom = WeakDom::new(b);
            source(dom.root(), MESH)
        };
        let new = |c: Content| InstanceBuilder::new("MeshPart").with_property("MeshContent", c);
        assert_eq!(of(new("rbxassetid://5".into())), Source::Id(5));
        assert_eq!(of(new(Content::none())), Source::Nothing);
        assert_eq!(of(new("rbxasset://x.mesh".into())), Source::Elsewhere);
        assert_eq!(of(new(Content::from_referent(Ref::new()))), Source::Object);
        assert_eq!(of(InstanceBuilder::new("MeshPart")), Source::Nothing);
        assert_eq!(of(InstanceBuilder::new("MeshPart").with_property("MeshId", ContentId::from("rbxassetid://6"))), Source::Id(6));
    }

    #[test]
    fn assets_library_reads_once_and_says_what_it_wants() {
        let l = Library::by_hand();
        assert_eq!(l.picture(1), Err(Missing::NotCached));
        assert_eq!(l.mesh(2, false).err(), Some(Missing::NotCached));
        assert_eq!(l.wanted(), BTreeSet::from([1, 2]));
        l.put(1, Ok(four_corners(8)));
        l.put(2, Err(Missing::NoAccess));
        let p = l.picture(1).unwrap();
        assert!(Arc::ptr_eq(&p, &l.picture(1).unwrap()));
        assert_eq!(l.mesh(2, false).err(), Some(Missing::NoAccess));
        assert!(l.wanted().is_empty());
        l.put(3, Ok(b"not a mesh".to_vec()));
        assert_eq!(l.mesh(3, false).err(), Some(Missing::Unreadable));
        let t = l.tally(&BTreeSet::from([1, 2, 3]));
        assert_eq!(t, Tally { drawn: 1, fetched: 0, missing: BTreeMap::from([(Missing::NoAccess, vec![2]), (Missing::Unreadable, vec![3])]) });

        let off = Library::off();
        assert_eq!(off.picture(1), Err(Missing::NotCached));
        assert!(off.wanted().is_empty(), "nothing is fetched with --assets off");
    }

    /// A normal map larger than is kept: its numbers are averaged as numbers, not as light.
    #[test]
    fn assets_big_data_maps_are_made_smaller_as_numbers() {
        let d = crate::cache::tests::temp("data-map");
        let cache = Cache::new(d.clone());
        // Columns of 0 and 255: as numbers they average to 128, as light to 188.
        let side = 2 * KEEP_SIDE as u32;
        let px: Vec<u8> = (0..side * side).flat_map(|i| if i % 2 == 0 { [0, 0, 0, 255] } else { [255, 255, 255, 255] }).collect();
        cache.store(5, &crate::render::encode_png(&px, side, side), Default::default()).unwrap();
        let l = Library::cached(cache);
        let (colours, numbers) = (l.picture(5).unwrap(), l.data(5).unwrap());
        assert_eq!((colours.levels[0].width, numbers.levels[0].width), (KEEP_SIDE, KEEP_SIDE));
        assert_eq!(colours.levels[0].rgba[0], 188);
        assert!(numbers.levels[0].rgba[0].abs_diff(128) <= 1, "{}", numbers.levels[0].rgba[0]);
        assert!(numbers.data && Arc::ptr_eq(&numbers, &l.data(5).unwrap()));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn assets_a_decals_id_leads_to_its_image_once() {
        let l = Library::by_hand();
        assert!(l.picture(1).is_err());
        l.put(1, Ok(decal_file("http://www.roblox.com/asset/?id=9")));
        assert_eq!(l.picture(1), Err(Missing::NotCached));
        assert_eq!(l.wanted(), BTreeSet::from([9]));
        assert_eq!(l.tally(&BTreeSet::from([1])).missing, BTreeMap::from([(Missing::NotCached, vec![9])]));
        l.put(9, Ok(four_corners(8)));
        assert!(Arc::ptr_eq(&l.picture(1).unwrap(), &l.picture(9).unwrap()));
        assert_eq!(l.tally(&BTreeSet::from([1])).drawn, 1);
        // A decal that names a decal, or itself, or nothing.
        l.put(2, Ok(decal_file("rbxassetid://3")));
        l.put(3, Ok(decal_file("rbxassetid://9")));
        assert_eq!(l.picture(2), Err(Missing::Unreadable));
        l.put(4, Ok(decal_file("rbxassetid://4")));
        l.put(5, Ok(decal_file("")));
        assert_eq!((l.picture(4), l.picture(5)), (Err(Missing::Unreadable), Err(Missing::Unreadable)));
    }
}

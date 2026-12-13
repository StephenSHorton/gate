//! Fetching assets from Roblox (spike S4, design section 4.6), with gate's own sign-in.
//!
//! Two requests an asset: Open Cloud's asset delivery says where the file is, and that server
//! (a CDN, at a signed address) gives it. **The credential goes only to Open Cloud**, and a
//! signed address is never printed, logged or kept: errors here are a [`Missing`], never text
//! from the HTTP client, which would name the address.
//!
//! At most [`AT_ONCE`] assets are fetched at a time, Roblox's rate headers are obeyed, and what
//! it refuses is remembered in the cache for a while.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gate_auth::TokenStore;

use crate::assets::{Library, Missing};
use crate::cache::{Cache, Facts, LIMIT};

const AT_ONCE: usize = 4;
/// Assets fetched for one file; the rest stay as they are.
const MOST: usize = 4000;
/// The largest file taken, packed and unpacked.
const MAX_FILE: usize = 64 << 20;
const MAX_ANSWER: usize = 1 << 20;
const TRIES: usize = 3;
/// The longest wait Roblox's rate headers can ask for: its window is a minute.
const MAX_PAUSE: Duration = Duration::from_secs(65);

/// What a server answered. Header names are lower case.
pub struct Reply {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

/// A header that signs a request. No `Debug`: it must not end up in a log.
#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    pub name: String,
    pub value: String,
}

/// A GET. Tests answer it themselves.
pub trait Http: Sync {
    /// None when the server couldn't be reached, or sent more than `limit` bytes.
    fn get(&self, url: &str, credential: Option<&Credential>, limit: usize, timeout: Duration) -> Option<Reply>;
}

/// Who is asking.
pub trait SignIn: Sync {
    /// The error is for a person, and holds no secret.
    fn credential(&self) -> Result<Credential, NoSignIn>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoSignIn {
    /// Nobody is signed in, rather than a sign-in that couldn't be renewed just now.
    pub nobody: bool,
    pub message: String,
}

/// The network.
pub struct Web(ureq::Agent);

impl Default for Web {
    fn default() -> Web {
        // No redirects: none is expected, and one could lead a credential elsewhere.
        Web(ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).redirects(0).build())
    }
}

impl Http for Web {
    fn get(&self, url: &str, credential: Option<&Credential>, limit: usize, timeout: Duration) -> Option<Reply> {
        let mut req = self.0.get(url).timeout(timeout);
        if let Some(c) = credential {
            req = req.set(&c.name, &c.value);
        }
        let resp = match req.call() {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r,
            // Its text names the address.
            Err(ureq::Error::Transport(_)) => return None,
        };
        let headers = resp.headers_names().into_iter().filter_map(|n| Some((n.to_ascii_lowercase(), resp.header(&n)?.to_string()))).collect();
        let status = resp.status();
        Some(Reply { status, headers, body: read_at_most(resp.into_reader(), limit)? })
    }
}

fn read_at_most(r: impl Read, limit: usize) -> Option<Vec<u8>> {
    let mut body = vec![];
    r.take(limit as u64 + 1).read_to_end(&mut body).ok()?;
    (body.len() <= limit).then_some(body)
}

/// Held while gate's sign-in is read and maybe renewed. A refresh token works once: a process
/// that ends between spending it and storing the next one signs the person out.
static RENEWING: Mutex<()> = Mutex::new(());

/// Waits until no sign-in is being renewed, and lets none start while the result is held.
/// Keep it until the process ends.
pub fn settle() -> MutexGuard<'static, ()> {
    RENEWING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// gate's stored sign-in, else its API key, as `gate place download` picks them, but never
/// deleted ([`Kept`]). Never in a test: it reads the person's credential store.
pub struct GateSignIn {
    /// `~/.gate`.
    pub dir: PathBuf,
    /// Whether one that ran out may be renewed: not when this process may be stopped meanwhile.
    pub renew: bool,
}

impl SignIn for GateSignIn {
    fn credential(&self) -> Result<Credential, NoSignIn> {
        let env = |k: &str| std::env::var(k).ok();
        let keys = gate_auth::KeyLookup { env: &env, dotenv: Some(self.dir.join(".env")), credential: &gate_auth::read_key_credential };
        self.from(gate_auth::Endpoints::default(), &gate_auth::SystemStore::new(&self.dir), &keys)
    }
}

impl GateSignIn {
    fn from(&self, ep: gate_auth::Endpoints, store: &dyn TokenStore, keys: &gate_auth::KeyLookup) -> Result<Credential, NoSignIn> {
        let _one = settle();
        // Before gate-auth would renew it, at a minute left: then only an API key is asked for.
        let skip = !self.renew && store.load().is_ok_and(|t| t.is_some_and(|t| t.expires_at <= gate_auth::now() + 90));
        let store = Kept { store, skip };
        let auth = gate_auth::Auth::stored(ep, &store, &self.dir, keys.env);
        match gate_auth::resolve(&auth, keys, &|_| ()) {
            Ok(c) => {
                let (name, value) = c.header();
                Ok(Credential { name: name.into(), value })
            }
            Err(_) if skip => Err(NoSignIn { nobody: false, message: "the sign-in needs renewing, and GATE_VIEW_TIMEOUT_SECS leaves too little time for it".into() }),
            Err(message) => Err(NoSignIn { nobody: message == gate_auth::NO_CREDENTIAL, message }),
        }
    }
}

/// The store, minus deleting. Roblox also refuses to renew a sign-in when the client secret is
/// missing, and a window opened from Explorer doesn't have gate's environment. A viewer never
/// signs the person out: gate does, when Roblox refuses gate too.
struct Kept<'a> {
    store: &'a dyn TokenStore,
    /// As if nobody were signed in.
    skip: bool,
}

impl TokenStore for Kept<'_> {
    fn load(&self) -> Result<Option<gate_auth::Tokens>, String> {
        if self.skip { Ok(None) } else { self.store.load() }
    }
    fn save(&self, t: &gate_auth::Tokens) -> Result<(), String> {
        self.store.save(t)
    }
    fn delete(&self) -> Result<(), String> {
        Ok(())
    }
    fn location(&self) -> String {
        self.store.location()
    }
    fn lock_path(&self) -> Option<PathBuf> {
        self.store.lock_path()
    }
}

/// How long to go on, and how to be told to stop.
pub struct Until<'a> {
    pub deadline: Option<Instant>,
    pub stop: &'a AtomicBool,
}

impl Until<'_> {
    fn over(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.deadline.is_some_and(|d| Instant::now() >= d)
    }
    /// For one request: at most a minute, and never past the end.
    fn left(&self) -> Duration {
        let most = Duration::from_secs(60);
        self.deadline.map_or(most, |d| d.saturating_duration_since(Instant::now()).clamp(Duration::from_millis(1), most))
    }
}

pub struct Fetcher<'a> {
    pub http: &'a dyn Http,
    pub sign_in: &'a dyn SignIn,
    /// Open Cloud, `https://apis.roblox.com`.
    pub apis: &'a str,
    pub cache: &'a Cache,
}

/// What the workers of one run share.
struct Shared<'a> {
    until: &'a Until<'a>,
    credential: Mutex<Credential>,
    /// Nobody asks Open Cloud before this.
    quiet_until: Mutex<Option<Instant>>,
}

/// An answer that may be different in a moment.
struct Again;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Fetcher<'_> {
    /// Fetches what `library` wants until it wants nothing more, calling `rebuild` (which
    /// builds the scene from it again) after each round: an image can turn out to be a decal
    /// that names the real one. With `every`, also that often while assets keep arriving.
    /// Gives back the assets that were downloaded; the error is why nothing could be.
    pub fn stock(&self, library: &Library, until: &Until, every: Option<Duration>, rebuild: &mut dyn FnMut()) -> Result<BTreeSet<u64>, NoSignIn> {
        let fetched = Mutex::new(BTreeSet::new());
        let mut asked = BTreeSet::new();
        loop {
            let wanted: BTreeSet<u64> = library.wanted().difference(&asked).copied().take(MOST - asked.len()).collect();
            if wanted.is_empty() || until.over() {
                break;
            }
            asked.extend(&wanted);
            // Only to fetch: nobody's credential is read for a file that has all it needs.
            let credential = match self.sign_in.credential() {
                Ok(c) => c,
                Err(e) => {
                    if !e.nobody {
                        wanted.iter().for_each(|id| library.put(*id, Err(Missing::Offline)));
                        rebuild();
                    }
                    return Err(e);
                }
            };
            let shared = Shared { until, credential: Mutex::new(credential), quiet_until: Mutex::new(None) };
            let (queue, changes) = (Mutex::new(wanted.into_iter()), AtomicUsize::new(0));
            let work = || loop {
                let Some(id) = lock(&queue).next() else { break };
                match self.one(id, &shared) {
                    Ok(here) => {
                        lock(&fetched).extend(here.fetched.then_some(id));
                        match here.bytes {
                            Some(b) => library.put(id, Ok(b)),
                            None => library.arrived(id),
                        }
                    }
                    Err(why) => library.put(id, Err(why)),
                }
                changes.fetch_add(1, Ordering::Relaxed);
            };
            std::thread::scope(|s| {
                let workers: Vec<_> = (0..AT_ONCE).map(|_| s.spawn(work)).collect();
                let (mut last, mut seen, mut pause) = (Instant::now(), 0, every.unwrap_or_default());
                while let Some(every) = every.filter(|_| workers.iter().any(|w| !w.is_finished())) {
                    std::thread::sleep(Duration::from_millis(50));
                    let now = changes.load(Ordering::Relaxed);
                    if now != seen && last.elapsed() > pause && !until.over() {
                        let start = Instant::now();
                        rebuild();
                        (seen, last) = (now, Instant::now());
                        // A big place takes long to build: not all the time.
                        pause = every.max(start.elapsed() * 4);
                    }
                }
                // Joined here, a worker that panicked costs only its own assets.
                workers.into_iter().for_each(|w| drop(w.join()));
            });
            if !until.stop.load(Ordering::Relaxed) {
                rebuild();
            }
        }
        self.cache.trim(LIMIT);
        Ok(fetched.into_inner().unwrap_or_else(PoisonError::into_inner))
    }

    /// One asset into the cache.
    fn one(&self, id: u64, shared: &Shared) -> Result<Here, Missing> {
        // Another viewer may have got it, or been refused, since the scene asked.
        match self.cache.get(id) {
            Ok(_) => return Ok(Here { bytes: None, fetched: false }),
            Err(Missing::NotCached) => {}
            Err(why) => return Err(why),
        }
        for n in 0..TRIES {
            match self.once(id, shared, n) {
                Ok(Ok((bytes, facts))) => {
                    let kept = self.cache.store(id, &bytes, facts).is_ok();
                    return Ok(Here { bytes: (!kept).then_some(bytes), fetched: true });
                }
                Ok(Err(why)) => return Err(why),
                Err(Again) => {}
            }
        }
        Err(Missing::Offline)
    }

    fn once(&self, id: u64, shared: &Shared, nth: usize) -> Result<Result<(Vec<u8>, Facts), Missing>, Again> {
        if !shared.wait(nth) {
            return Ok(Err(Missing::Offline));
        }
        let credential = lock(&shared.credential).clone();
        let url = format!("{}/asset-delivery-api/v1/assetId/{id}", self.apis);
        let r = self.http.get(&url, Some(&credential), MAX_ANSWER, shared.until.left()).ok_or(Again)?;
        shared.obey(&r);
        let answer: serde_json::Value = serde_json::from_slice(&r.body).unwrap_or_default();
        // Refusals come with HTTP 200 and an `errors` list, so that is read before `location`.
        let error = &answer["errors"][0];
        let refused = |why| {
            let _ = self.cache.refuse(id, why);
            Ok(Err(why))
        };
        match (r.status, error["code"].as_u64()) {
            (200, None) if error.is_null() => {}
            (200, Some(403 | 409)) => return refused(Missing::NoAccess),
            (200 | 404, Some(404)) => return refused(Missing::NotFound),
            // The sign-in itself, not this asset: it may have run out meanwhile.
            (401 | 403, _) | (200, Some(401)) => {
                let mut held = lock(&shared.credential);
                if *held == credential {
                    match self.sign_in.credential() {
                        Ok(new) if new != credential => *held = new,
                        _ => return Ok(Err(Missing::NoAccess)),
                    }
                }
                return Err(Again);
            }
            _ => return Err(Again),
        }
        let Some(location) = answer["location"].as_str().filter(|l| l.starts_with("https://")) else { return Ok(Err(Missing::Unreadable)) };
        // No credential: this is another server, and the address is signed.
        let file = self.http.get(location, None, MAX_FILE, shared.until.left()).filter(|f| f.status == 200).ok_or(Again)?;
        let packed = file.body.starts_with(&[0x1f, 0x8b]);
        let size = answer["assetMetadatas"].as_array().and_then(|m| m.iter().find(|m| m["metadataType"] == 1)).and_then(|m| m["value"].as_str()?.parse::<usize>().ok());
        let sent = file.body.len();
        let bytes = if packed { read_at_most(flate2::read::GzDecoder::new(&file.body[..]), MAX_FILE).ok_or(Again)? } else { file.body };
        // Cut short on the way.
        if bytes.is_empty() || size.is_some_and(|n| n != sent && n != bytes.len()) {
            return Err(Again);
        }
        let facts = Facts {
            asset_type: answer["assetTypeId"].as_u64().and_then(|n| n.try_into().ok()),
            version: r.headers.get("roblox-assetversionnumber").and_then(|v| v.parse().ok()),
        };
        Ok(Ok((bytes, facts)))
    }
}

/// An asset that is there now.
struct Here {
    /// Only when the cache couldn't keep it.
    bytes: Option<Vec<u8>>,
    fetched: bool,
}

impl Shared<'_> {
    /// Waits out Roblox's rate limit, and a moment before a second try. False when time is up.
    fn wait(&self, nth: usize) -> bool {
        let start = Instant::now();
        let own = Duration::from_millis(300) * nth as u32;
        loop {
            if self.until.over() {
                return false;
            }
            let quiet = lock(&self.quiet_until).is_some_and(|t| Instant::now() < t);
            if !quiet && start.elapsed() >= own {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Reads the rate headers: none left, or told to wait, and everybody waits.
    fn obey(&self, r: &Reply) {
        let number = |name: &str| r.headers.get(name).and_then(|v| v.split([',', ';']).next()?.trim().parse::<u64>().ok());
        if r.status == 429 || number("x-ratelimit-remaining") == Some(0) {
            let secs = number("x-ratelimit-reset").or(number("retry-after")).unwrap_or(5).max(1);
            let until = Instant::now() + Duration::from_secs(secs).min(MAX_PAUSE);
            let mut q = lock(&self.quiet_until);
            *q = Some(q.map_or(until, |t| t.max(until)));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::assets::tests::decal_file;
    use crate::picture::tests::four_corners;
    use std::collections::HashMap;

    pub const APIS: &str = "https://apis.example";

    /// Status, headers, body.
    type Answer = (u16, Vec<(&'static str, &'static str)>, String);

    /// Open Cloud and a CDN, from a table. Remembers what it was asked and with what.
    #[derive(Default)]
    pub struct Fake {
        /// Open Cloud's answers by asset. Used up from the front; the
        /// last one stays.
        pub api: Mutex<HashMap<u64, Vec<Answer>>>,
        pub files: Mutex<HashMap<u64, Vec<u8>>>,
        pub asked: Mutex<Vec<(String, Option<String>)>>,
        now: AtomicUsize,
        most: AtomicUsize,
    }

    impl Fake {
        pub fn with(files: impl IntoIterator<Item = (u64, Vec<u8>)>) -> Fake {
            let f = Fake::default();
            for (id, bytes) in files {
                let body = format!(r#"{{"location":"https://cdn.example/{id}?Signature=SECRET","assetTypeId":4,"assetMetadatas":[{{"metadataType":1,"value":"{}"}}]}}"#, bytes.len());
                f.api.lock().unwrap().insert(id, vec![(200, vec![("roblox-assetversionnumber", "3")], body)]);
                f.files.lock().unwrap().insert(id, bytes);
            }
            f
        }
        pub fn answer(&self, id: u64, status: u16, headers: Vec<(&'static str, &'static str)>, body: &str) {
            let mut api = self.api.lock().unwrap();
            let v = api.entry(id).or_default();
            let at = v.len().saturating_sub(usize::from(self.files.lock().unwrap().contains_key(&id)));
            v.insert(at, (status, headers, body.into()));
        }
        pub fn asked_for(&self, part: &str) -> usize {
            self.asked.lock().unwrap().iter().filter(|(u, _)| u.contains(part)).count()
        }
    }

    impl Http for Fake {
        fn get(&self, url: &str, credential: Option<&Credential>, limit: usize, _: Duration) -> Option<Reply> {
            self.most.fetch_max(self.now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(5));
            self.now.fetch_sub(1, Ordering::SeqCst);
            self.asked.lock().unwrap().push((url.into(), credential.map(|c| c.value.clone())));
            if let Some(id) = url.strip_prefix("https://apis.example/asset-delivery-api/v1/assetId/") {
                let mut api = self.api.lock().unwrap();
                let v = api.get_mut(&id.parse().unwrap())?;
                let (status, headers, body) = if v.len() > 1 { v.remove(0) } else { v[0].clone() };
                return Some(Reply { status, headers: headers.into_iter().map(|(k, v)| (k.into(), v.into())).collect(), body: body.into_bytes() });
            }
            let id = url.strip_prefix("https://cdn.example/")?.split('?').next()?.parse().unwrap();
            let body = self.files.lock().unwrap().get(&id).cloned()?;
            (body.len() <= limit).then_some(Reply { status: 200, headers: BTreeMap::new(), body })
        }
    }

    /// Gives the next of its tokens each time; none is nobody signed in.
    pub struct Tokens(pub Mutex<Vec<&'static str>>);

    impl SignIn for Tokens {
        fn credential(&self) -> Result<Credential, NoSignIn> {
            let mut t = self.0.lock().unwrap();
            let one = if t.len() > 1 { Some(t.remove(0)) } else { t.first().copied() };
            one.map(|t| Credential { name: "Authorization".into(), value: t.into() }).ok_or(NoSignIn { nobody: true, message: "nobody".into() })
        }
    }

    pub fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-view-fetch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Asks `library` for `ids` as images, and fetches what it wants.
    fn run(fake: &Fake, tokens: &[&'static str], dir: &std::path::Path, library: &Library, ids: &[u64], deadline: Duration) -> Result<BTreeSet<u64>, NoSignIn> {
        let (cache, stop) = (Cache::new(dir.into()), AtomicBool::new(false));
        let sign_in = Tokens(Mutex::new(tokens.to_vec()));
        let f = Fetcher { http: fake, sign_in: &sign_in, apis: APIS, cache: &cache };
        let mut build = || ids.iter().for_each(|id| drop(library.picture(*id)));
        build();
        f.stock(library, &Until { deadline: Some(Instant::now() + deadline), stop: &stop }, None, &mut build)
    }

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn fetch_gets_assets_and_keeps_the_credential_from_the_cdn() {
        let d = temp("gets");
        let mut packed = vec![];
        flate2::read::GzEncoder::new(&four_corners(8)[..], flate2::Compression::fast()).read_to_end(&mut packed).unwrap();
        let fake = Fake::with((1..=12).map(|id| (id, if id == 12 { packed.clone() } else { four_corners(8) })));
        let lib = Library::cached(Cache::new(d.clone()));
        let ids: Vec<u64> = (1..=12).collect();
        assert_eq!(run(&fake, &["Bearer T"], &d, &lib, &ids, LONG), Ok(ids.iter().copied().collect()));
        assert!(ids.iter().all(|id| lib.picture(*id).is_ok()));
        let asked = std::mem::take(&mut *fake.asked.lock().unwrap());
        assert_eq!(asked.len(), 24);
        for (url, credential) in &asked {
            assert_eq!(credential.as_deref(), url.starts_with(APIS).then_some("Bearer T"), "{url}");
        }
        assert!((2..=AT_ONCE).contains(&fake.most.load(Ordering::SeqCst)), "{}", fake.most.load(Ordering::SeqCst));
        // Nothing secret is on disk.
        for e in std::fs::read_dir(d.join("index")).unwrap().flatten() {
            let text = std::fs::read_to_string(e.path()).unwrap();
            assert!(!text.contains("SECRET") && !text.contains("cdn") && !text.contains("Bearer") && text.contains("\"version\":3"), "{text}");
        }
        // The next viewer asks for nothing, and needs no sign-in.
        let lib = Library::cached(Cache::new(d.clone()));
        assert_eq!(run(&fake, &[], &d, &lib, &ids, LONG), Ok(BTreeSet::new()));
        assert!(fake.asked.lock().unwrap().is_empty() && lib.picture(12).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fetch_reads_refusals_from_a_200_and_remembers_them() {
        let d = temp("refused");
        let fake = Fake::default();
        fake.answer(1, 200, vec![], r#"{"errors":[{"code":403,"customErrorCode":1,"message":"x"}]}"#);
        fake.answer(2, 200, vec![], r#"{"errors":[{"code":409}],"location":"https://cdn.example/2"}"#);
        fake.answer(3, 200, vec![], r#"{"errors":[{"code":404,"customErrorCode":14}]}"#);
        // The server's trouble is nobody's refusal.
        fake.answer(4, 500, vec![], "oops");
        fake.answer(5, 200, vec![], r#"{"location":"http://cdn.example/5"}"#);
        let want = [Missing::NoAccess, Missing::NoAccess, Missing::NotFound, Missing::Offline, Missing::Unreadable];
        let lib = Library::cached(Cache::new(d.clone()));
        assert_eq!(run(&fake, &["T"], &d, &lib, &[1, 2, 3, 4, 5], LONG), Ok(BTreeSet::new()));
        assert_eq!([1, 2, 3, 4, 5].map(|id| lib.picture(id).unwrap_err()), want);
        assert_eq!((fake.asked_for("assetId/4"), fake.asked_for("cdn.example")), (TRIES, 0));
        let cache = Cache::new(d.clone());
        assert_eq!([1, 2, 3, 4].map(|id| cache.get(id).unwrap_err()), [Missing::NoAccess, Missing::NoAccess, Missing::NotFound, Missing::NotCached]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fetch_waits_when_roblox_says_so() {
        let d = temp("rate");
        let fake = Fake::with([(1, four_corners(8)), (2, four_corners(4))]);
        fake.answer(1, 429, vec![("x-ratelimit-reset", "1")], "");
        let lib = Library::cached(Cache::new(d.clone()));
        let start = Instant::now();
        assert_eq!(run(&fake, &["T"], &d, &lib, &[1, 2], LONG).unwrap().len(), 2);
        assert!(start.elapsed() >= Duration::from_secs(1));
        assert_eq!(fake.asked_for("assetId/1"), 2);
        // A wait past the deadline isn't waited for.
        let _ = std::fs::remove_dir_all(&d);
        let fake = Fake::with([(1, four_corners(8))]);
        fake.answer(1, 429, vec![("x-ratelimit-remaining", "0"), ("x-ratelimit-reset", "50")], "");
        let lib = Library::cached(Cache::new(d.clone()));
        let start = Instant::now();
        assert_eq!(run(&fake, &["T"], &d, &lib, &[1], Duration::from_millis(400)), Ok(BTreeSet::new()));
        assert!(start.elapsed() < Duration::from_secs(20));
        assert_eq!(lib.picture(1), Err(Missing::Offline));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn fetch_asks_again_with_a_renewed_sign_in_and_follows_a_decal() {
        let d = temp("renew");
        let fake = Fake::with([(1, decal_file("rbxassetid://2")), (2, four_corners(8))]);
        fake.answer(1, 401, vec![], "");
        let lib = Library::cached(Cache::new(d.clone()));
        // The decal, then the image it names, in a second round.
        assert_eq!(run(&fake, &["old", "new"], &d, &lib, &[1], LONG), Ok(BTreeSet::from([1, 2])));
        assert!(lib.picture(1).is_ok());
        let who: Vec<Option<String>> = fake.asked.lock().unwrap().iter().filter(|a| a.0.ends_with("assetId/1")).map(|a| a.1.clone()).collect();
        assert_eq!(who, [Some("old".to_string()), Some("new".to_string())]);
        // The same sign-in again won't help.
        let fake = Fake::default();
        fake.answer(7, 403, vec![], "Invalid authentication data");
        let lib = Library::cached(Cache::new(d.clone()));
        run(&fake, &["old"], &d, &lib, &[7], LONG).unwrap();
        assert_eq!((lib.picture(7), fake.asked_for("assetId/7")), (Err(Missing::NoAccess), 1));
        assert_eq!(Cache::new(d.clone()).get(7), Err(Missing::NotCached), "not remembered");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Roblox refuses to renew without the client secret. gate signs the person out then; a
    /// viewer, which may not have gate's environment, keeps the sign-in as it was.
    #[test]
    fn fetch_never_drops_the_sign_in_roblox_refuses_to_renew() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let ep = gate_auth::Endpoints { oauth: url.clone(), apis: url };
        let answers = std::thread::spawn(move || {
            for (status, body) in [(401, r#"{"error":"invalid_client"}"#), (200, r#"{"access_token":"at2","refresh_token":"rt2","expires_in":900}"#)] {
                server.recv().unwrap().respond(tiny_http::Response::from_string(body).with_status_code(status)).unwrap();
            }
        });
        let dir = temp("kept");
        let old = gate_auth::Tokens {
            access_token: "at".into(),
            refresh_token: Some("rt".into()),
            expires_at: 5,
            refreshed_at: 1,
            scope: String::new(),
            client_id: "c".into(),
            user_id: None,
            user_name: None,
            display_name: None,
        };
        let store = gate_auth::MemStore(Mutex::new(Some(old.clone())));
        let keys = gate_auth::KeyLookup { env: &|_| None, dotenv: None, credential: &|| None };
        let ask = |renew| GateSignIn { dir: dir.clone(), renew }.from(ep.clone(), &store, &keys);
        // May be stopped at any moment: nothing is asked.
        assert!(!ask(false).err().unwrap().nobody);
        let env = |k: &str| (k == "ROBLOX_API_KEY").then(|| "key".to_string());
        let with_key = gate_auth::KeyLookup { env: &env, dotenv: None, credential: &|| None };
        let key = GateSignIn { dir: dir.clone(), renew: false }.from(ep.clone(), &store, &with_key).ok().unwrap();
        assert_eq!((key.name.as_str(), key.value.as_str()), ("x-api-key", "key"));
        let no = ask(true).err().unwrap();
        assert!(!no.nobody && !no.message.contains("rt"), "{}", no.message);
        assert_eq!(store.load().unwrap(), Some(old));
        assert!(ask(true).is_ok_and(|c| c.value == "Bearer at2"));
        assert_eq!(store.load().unwrap().unwrap().refresh_token.as_deref(), Some("rt2"));
        answers.join().unwrap();
        assert!(ask(false).is_ok(), "still good: no renewing needed");
        store.delete().unwrap();
        assert!(ask(true).err().unwrap().nobody && ask(false).err().unwrap().nobody);
    }

    #[test]
    fn fetch_does_without_a_sign_in_and_drops_cut_files() {
        let d = temp("nobody");
        let fake = Fake::with([(1, four_corners(8))]);
        let lib = Library::cached(Cache::new(d.clone()));
        assert!(run(&fake, &[], &d, &lib, &[1], LONG).unwrap_err().nobody);
        assert_eq!(lib.picture(1), Err(Missing::NotCached));
        assert!(fake.asked.lock().unwrap().is_empty() && !d.exists());
        // Half the file came, every time.
        fake.files.lock().unwrap().get_mut(&1).unwrap().truncate(20);
        run(&fake, &["T"], &d, &lib, &[1], LONG).unwrap();
        assert_eq!((lib.picture(1), fake.asked_for("cdn.example/1")), (Err(Missing::Offline), TRIES));
        let _ = std::fs::remove_dir_all(&d);
    }
}

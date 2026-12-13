//! Building a scene with its assets: first from what is on this computer, then, when fetching
//! is asked for, again as they arrive. One way for a headless run, which waits for it, and the
//! window, which draws the first scene at once and swaps in each later one ([`Loader`]).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

use rbx_dom_weak::WeakDom;

use crate::assets::Library;
use crate::cache::Cache;
use crate::cli::Assets;
use crate::fetch::{Fetcher, GateSignIn, NoSignIn, Until, Web};
use crate::load::Kind;
use crate::scene::{scene_of_dom, Scene, SceneOptions, SceneRefs};

/// Where a run's assets come from.
pub enum Stock<'a> {
    Off,
    Cache(&'a Cache),
    Fetch(Fetcher<'a>),
}

impl Stock<'_> {
    /// Calls `build` at least once, and again (see [`Fetcher::stock`]) as assets arrive. Gives
    /// back how many were downloaded; the error is why none could be.
    pub fn run(&self, hide: &[String], until: &Until, every: Option<Duration>, build: &mut dyn FnMut(&SceneOptions)) -> Result<usize, NoSignIn> {
        let library = match self {
            Stock::Off => Library::off(),
            Stock::Cache(c) => Library::cached((*c).clone()),
            Stock::Fetch(f) => Library::cached(f.cache.clone()),
        };
        let opts = SceneOptions { hide: hide.to_vec(), library: Arc::new(library) };
        build(&opts);
        match self {
            Stock::Fetch(f) => f.stock(&opts.library, until, every, &mut || build(&opts)).map(|got: BTreeSet<u64>| got.len()),
            _ => Ok(0),
        }
    }
}

/// [`Stock`] as `--assets` asks for it, on this computer's cache, sign-in and network: never
/// in a test. Without a home folder there is nowhere to keep assets, and it is off. `renew`:
/// see [`GateSignIn`].
pub fn with_stock<T>(assets: Assets, renew: bool, run: impl FnOnce(&Stock) -> T) -> T {
    let (Some(dir), true) = (Cache::default_dir(), assets != Assets::Off) else { return run(&Stock::Off) };
    let cache = Cache::new(dir);
    let Some(home) = gate_auth::gate_dir().filter(|_| assets == Assets::Fetch) else { return run(&Stock::Cache(&cache)) };
    let (http, sign_in, ep) = (Web::default(), GateSignIn { dir: home, renew }, gate_auth::Endpoints::default());
    run(&Stock::Fetch(Fetcher { http: &http, sign_in: &sign_in, apis: &ep.apis, cache: &cache }))
}

/// The window's background work: scenes with more and more of their assets. Dropping it stops
/// the work at the next asset.
#[derive(Debug)]
pub struct Loader {
    scenes: Receiver<(Scene, SceneRefs)>,
    stop: Arc<AtomicBool>,
}

impl Loader {
    /// `wake` is called after each scene, and may be called after the loader is dropped.
    pub fn start(dom: Arc<WeakDom>, kind: Kind, assets: Assets, wake: impl Fn() + Send + 'static) -> Loader {
        let (send, scenes) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::spawn(move || {
            with_stock(assets, true, |stock| {
                stream(stock, &dom, kind, &stopped, Duration::from_millis(1500), &mut |s| {
                    if send.send(s).is_ok() {
                        wake();
                    }
                })
            })
        });
        Loader { scenes, stop }
    }

    /// The first scene, when it is ready in time.
    pub fn first(&self, wait: Duration) -> Option<(Scene, SceneRefs)> {
        self.scenes.recv_timeout(wait).ok()
    }

    /// The newest scene that is ready.
    pub fn newest(&self) -> Option<(Scene, SceneRefs)> {
        self.scenes.try_iter().last()
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Sends each scene that differs in its assets from the one before, starting from none drawn.
fn stream(stock: &Stock, dom: &WeakDom, kind: Kind, stop: &AtomicBool, every: Duration, send: &mut dyn FnMut((Scene, SceneRefs))) {
    let mut last = None;
    // Not signed in, or no network: the boxes stay, and the bar counts them.
    let _ = stock.run(&[], &Until { deadline: None, stop }, Some(every), &mut |opts| {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let (scene, refs) = scene_of_dom(dom, kind, opts);
        let new = scene.assets.drawn + scene.assets.missing.values().map(Vec::len).sum::<usize>() > 0 && last.as_ref() != Some(&scene.assets);
        if new {
            last = Some(scene.assets.clone());
            send((scene, refs));
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::assets::Missing;
    use crate::fetch::tests::{temp, Fake, Tokens, APIS};
    use crate::filemesh::files;
    use crate::mesh::{unit, Shape};
    use crate::picture::tests::four_corners;
    use rbx_dom_weak::types::{Content, Vector3};
    use rbx_dom_weak::InstanceBuilder;
    use std::sync::Mutex;

    /// Two MeshParts, one with an image, and a part with a decal.
    pub fn model() -> WeakDom {
        let uri = |id: u64| Content::from(format!("rbxassetid://{id}"));
        let mesh = |name: &str, id: u64| InstanceBuilder::new("MeshPart").with_name(name).with_property("MeshContent", uri(id)).with_property("Size", Vector3::new(2., 2., 2.));
        let m = InstanceBuilder::new("Model")
            .with_name("M")
            .with_child(mesh("A", 1))
            .with_child(mesh("B", 2).with_property("TextureContent", uri(3)))
            .with_child(InstanceBuilder::new("Part").with_name("C").with_child(InstanceBuilder::new("Decal").with_property("TextureContent", uri(4))));
        WeakDom::new(InstanceBuilder::new("DataModel").with_child(m))
    }

    pub fn shop() -> Fake {
        let ball = files::v2(&unit(Shape::Ball));
        Fake::with([(1, ball.clone()), (2, ball), (3, four_corners(8)), (4, four_corners(8))])
    }

    #[test]
    fn stock_streams_scenes_until_everything_is_there() {
        let d = temp("stream");
        let (cache, fake, dom, stop) = (Cache::new(d.clone()), shop(), model(), AtomicBool::new(false));
        let run = |tokens: Vec<&'static str>| {
            let sign_in = Tokens(Mutex::new(tokens));
            let mut got = vec![];
            let stock = Stock::Fetch(Fetcher { http: &fake, sign_in: &sign_in, apis: APIS, cache: &cache });
            stream(&stock, &dom, Kind::Model, &stop, Duration::ZERO, &mut |(s, refs)| {
                assert_eq!(refs.draws.len(), s.draws.len());
                got.push((s.counts.approximated, s.assets.drawn));
            });
            got
        };
        // Nobody signed in: the cache's scene, which has nothing yet.
        assert_eq!(run(vec![]), [(3, 0)]);
        let got = run(vec!["T"]);
        assert_eq!((got[0], got.last()), ((3, 0), Some(&(0, 4))), "{got:?}");
        assert!(got.is_sorted_by_key(|g| g.1), "{got:?}");
        // All on this computer: one scene, complete, and nothing asked.
        let asked = fake.asked.lock().unwrap().len();
        assert_eq!(run(vec![]), [(0, 4)]);
        assert_eq!(fake.asked.lock().unwrap().len(), asked);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stock_stops_when_told() {
        let d = temp("stop");
        let (cache, fake, dom, stop) = (Cache::new(d.clone()), shop(), model(), AtomicBool::new(false));
        let sign_in = Tokens(Mutex::new(vec!["T"]));
        let stock = Stock::Fetch(Fetcher { http: &fake, sign_in: &sign_in, apis: APIS, cache: &cache });
        let mut n = 0;
        stream(&stock, &dom, Kind::Model, &stop, Duration::ZERO, &mut |_| {
            n += 1;
            stop.store(true, Ordering::Relaxed);
        });
        assert_eq!((n, fake.asked.lock().unwrap().len()), (1, 0));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stock_off_names_every_asset_and_looks_nowhere() {
        let dom = model();
        let mut s = None;
        let stop = AtomicBool::new(false);
        let until = Until { deadline: None, stop: &stop };
        assert_eq!(Stock::Off.run(&[], &until, None, &mut |o| s = Some(scene_of_dom(&dom, Kind::Model, o).0)), Ok(0));
        let s = s.unwrap();
        assert_eq!(s.assets.missing[&Missing::NotCached], [1, 2, 4], "B is a box, so its image isn't asked for");
        assert!(s.approximations.iter().all(|a| a.detail.as_ref().unwrap().contains("assets are off") && a.reason == Some(Missing::NotCached)));
    }
}

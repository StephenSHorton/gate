//! Serve's side of a holder: what a job handle is on Windows (design sections 2 and 3). Serve
//! calls it under a lock the plugin's heartbeat needs, so what is asked often only reads the
//! holder's last report or makes one system call.

use crate::record::{self, Id, Verdict};
use crate::route::{self, Route};
use crate::tree::Tree;
use crate::{sign_in, sweep, sys};
use crate::wire::{Ask, Asked, Say, Start, Why, WIRE};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const START_LIMIT: Duration = Duration::from_secs(5);
const ANSWER_LIMIT: Duration = Duration::from_secs(2);
/// A kill's answer: the holder may first wait for Studio's sign-in ([`sign_in`]).
const KILL_LIMIT: Duration = Duration::from_micros(sign_in::CAP_US + 2_000_000);
/// How long a dead Studio's report is waited for, once.
const REPORT_LIMIT: Duration = Duration::from_secs(1);
/// How long what a dead holder still said is read.
const LAST_WORDS: Duration = Duration::from_millis(500);

/// How to start one Studio.
#[derive(Debug, Clone)]
pub struct Launch {
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Where records go. Required: nothing falls back to the person's own `~/.gate`.
    pub record_dir: Option<PathBuf>,
    pub copy: Option<String>,
    pub file: Option<PathBuf>,
    pub memory_cap_mb: Option<u64>,
    /// `None`: [`Route::pick`] decides (and, for a fake Studio, [`route::ROUTE_ENV`]).
    pub route: Option<Route>,
    /// The gate program, run as `<holder> __hold`, and its version.
    pub holder: PathBuf,
    pub version: String,
}

/// A hidden Studio. Dropping it ends the Studio, unless it was handed over.
pub struct Job(Arc<Inner>);

struct Inner {
    /// Set before anyone gets the job.
    studio: OnceLock<Id>,
    key: String,
    /// What the Studio's program is called.
    program: String,
    sock: UnixStream,
    state: Mutex<State>,
    news: Condvar,
}

#[derive(Default)]
struct State {
    next_id: u64,
    answers: HashMap<u64, Say>,
    children: Vec<Id>,
    shown: u32,
    /// Of those, while it started.
    shown_starting: u32,
    another: Option<u32>,
    ended: Option<(Option<u32>, u64)>,
    why: Option<String>,
    /// The connection or the holder is gone: no more news.
    closed: bool,
    holder_gone: bool,
    handed_over: bool,
    waited: bool,
}

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job").field("studio", &self.0.studio.get()).field("key", &self.0.key).finish()
    }
}

/// Starts a Studio under a new holder.
pub fn launch(l: &Launch) -> Result<Job, String> {
    let dir = l.record_dir.clone().ok_or("gate starts no Studio without a folder to record it in")?;
    route::check(&l.exe)?;
    route::check(&l.exe.canonicalize().map_err(|e| format!("can't find {}: {e}", l.exe.display()))?)?;
    let asked = l.route.or_else(|| route::asked_by_test(&l.exe, std::env::var(route::ROUTE_ENV).ok().as_deref()));
    let serve = sys::me().ok_or("gate can't read its own start time")?;
    let holder_err = |e: std::io::Error| format!("can't start the Studio's holder ({} __hold): {e}", l.holder.display());
    let (ours, theirs) = UnixStream::pair().map_err(holder_err)?;
    // The command, and with it our copy of their end, is gone after this statement: else the
    // holder's death would never show as end-of-file.
    let mut child = Command::new(&l.holder)
        .arg("__hold")
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(holder_err)?;
    let key = sys::random_hex(16);
    let inner = match connect(ours, key.clone(), &l.exe.canonicalize().unwrap_or_else(|_| l.exe.clone())) {
        Ok(i) => i,
        Err(e) => {
            // Its socket is closed, so it ends; it is ours to reap.
            let _ = child.wait();
            return Err(e);
        }
    };
    watch_holder(&inner, dir.clone(), move || {
        let _ = child.wait();
    });
    let start = Start {
        v: WIRE,
        version: l.version.clone(),
        key,
        dir,
        copy: l.copy.clone(),
        file: l.file.clone(),
        route: Route::pick(asked),
        exe: l.exe.clone(),
        args: l.args.clone(),
        cwd: l.cwd.clone(),
        memory_cap_mb: l.memory_cap_mb.filter(|mb| *mb > 0),
        serve,
    };
    match inner.ask(Ask::Start(Box::new(start)), START_LIMIT) {
        Ok(Say::Started { studio, .. }) => {
            let _ = inner.studio.set(studio);
            Ok(Job(inner))
        }
        other => {
            let _ = inner.sock.shutdown(Shutdown::Both); // it kills what it has
            Err(format!("can't start Studio: {}", other.err().unwrap_or_else(|| "its holder gave a strange answer".into())))
        }
    }
}

/// Takes over a Studio the last serve handed over, found by its record.
pub fn adopt(dir: &Path, studio: Id) -> Result<Job, String> {
    let rec = record::all(dir)?.into_iter().find(|r| r.main() == Some(studio));
    let rec = rec.ok_or_else(|| {
        format!("process {} isn't a Studio that was handed over: gate has no record of it (it exited, or the pid was reused)", studio.pid)
    })?;
    let door = rec.handover.ok_or_else(|| format!("Studio {} wasn't handed over", studio.pid))?;
    let serve = sys::me().ok_or("gate can't read its own start time")?;
    let sock = UnixStream::connect(&door.socket).map_err(|e| format!("can't reach the holder of Studio {}: {e}", studio.pid))?;
    let exe = rec.exe.ok_or_else(|| format!("Studio {} was started by an older gate", studio.pid))?;
    let inner = connect(sock, rec.key, &exe)?;
    let _ = inner.studio.set(studio);
    match inner.ask(Ask::Adopt { v: WIRE, token: door.token, serve }, START_LIMIT) {
        Ok(Say::Adopted { studio: s, children, shown, shown_starting, another, .. }) if s == studio => {
            let mut st = inner.state();
            st.children = children;
            st.another = another.or(st.another);
            st.shown = st.shown.max(shown);
            st.shown_starting = st.shown_starting.max(shown_starting);
            drop(st);
        }
        other => {
            let _ = inner.sock.shutdown(Shutdown::Both);
            return Err(format!("can't take over Studio {}: {}", studio.pid, other.err().unwrap_or_else(|| "another Studio".into())));
        }
    }
    let holder = rec.holder;
    watch_holder(&inner, dir.to_path_buf(), move || {
        while sys::prove(holder) != Verdict::Gone {
            sys::wait_exit(holder.pid, Duration::from_secs(3600));
        }
    });
    Ok(Job(inner))
}

/// Starts reading what a holder says.
fn connect(sock: UnixStream, key: String, exe: &Path) -> Result<Arc<Inner>, String> {
    let err = |e: std::io::Error| format!("can't talk to the Studio's holder: {e}");
    sock.set_write_timeout(Some(ANSWER_LIMIT)).map_err(err)?;
    let lines = BufReader::new(sock.try_clone().map_err(err)?).lines();
    let program = exe.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let inner = Arc::new(Inner { studio: OnceLock::new(), key, program, sock, state: Mutex::default(), news: Condvar::new() });
    let reader = inner.clone();
    let read = move || {
        for say in lines.map_while(Result::ok).filter_map(|l| serde_json::from_str(&l).ok()) {
            reader.heard(say);
        }
        reader.state().closed = true;
        reader.news.notify_all();
    };
    std::thread::Builder::new().name("studio-news".into()).spawn(read).map_err(err)?;
    Ok(inner)
}

/// Waits for the holder to end, then ends what it left, if it left anything.
fn watch_holder(inner: &Arc<Inner>, dir: PathBuf, wait: impl FnOnce() + Send + 'static) {
    let inner = inner.clone();
    let watch = move || {
        wait();
        inner.state().holder_gone = true;
        // Its last words may still be unread. End-of-file follows them, unless another process
        // inherited the socket: so not for long.
        inner.until(LAST_WORDS, |_| None::<()>);
        let mut st = inner.state();
        st.closed = true;
        if st.ended.is_none() && st.why.is_none() {
            // Said before the kill below, or that would read as the Studio's own exit.
            st.why = Why::HolderGone.text();
        }
        drop(st);
        inner.news.notify_all();
        sweep::after_holder(&dir, &inner.key);
    };
    // Without this thread end-of-file and the next sweep remain.
    let _ = std::thread::Builder::new().name("studio-holder".into()).spawn(watch);
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn heard(&self, say: Say) {
        let mut st = self.state();
        match say {
            Say::Tree { children } => st.children = children,
            Say::Shown { total, booting } => {
                st.shown = total;
                if booting {
                    st.shown_starting = total;
                }
            }
            Say::Another { pid } => st.another = Some(pid),
            Say::Dying { why } => st.why = Some(why),
            Say::Ended { code, at, why } => {
                st.ended = Some((code, at));
                st.why = why.or(st.why.take());
            }
            answer => {
                if let Some(id) = answer.answers() {
                    st.answers.insert(id, answer);
                }
            }
        }
        self.news.notify_all();
    }

    /// Waits until `done` finds something, no more news can come, or the time is up.
    fn until<T>(&self, limit: Duration, mut done: impl FnMut(&mut State) -> Option<T>) -> Option<T> {
        let end = Instant::now() + limit;
        let mut st = self.state();
        loop {
            if let Some(t) = done(&mut st) {
                return Some(t);
            }
            let left = end.saturating_duration_since(Instant::now());
            if st.closed || left.is_zero() {
                return None;
            }
            st = self.news.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn ask(&self, ask: Ask, limit: Duration) -> Result<Say, String> {
        let id = {
            let mut st = self.state();
            if st.closed {
                return Err("its holder process is gone".into());
            }
            st.next_id += 1;
            st.next_id
        };
        let mut line = serde_json::to_vec(&Asked { id, ask }).map_err(|e| e.to_string())?;
        line.push(b'\n');
        (&self.sock).write_all(&line).map_err(|e| format!("can't reach its holder process: {e}"))?;
        match self.until(limit, |st| st.answers.remove(&id)) {
            Some(Say::No { why, .. }) => Err(why),
            Some(say) => Ok(say),
            None if self.state().closed => Err("its holder process ended".into()),
            None => Err("its holder process doesn't answer".into()),
        }
    }

    /// How long the holder gets to end its Studio.
    fn kill_limit(&self) -> Duration {
        let waits = self.studio().and_then(|s| sys::program(s.pid)).is_some_and(|p| sign_in::matters(Path::new(&p)));
        if waits { KILL_LIMIT } else { ANSWER_LIMIT }
    }

    fn studio(&self) -> Option<Id> {
        self.studio.get().copied()
    }

    fn ids(&self) -> Vec<Id> {
        self.studio().into_iter().chain(self.state().children.iter().copied()).collect()
    }

    /// When the holder won't: kills what is proven to be this Studio's.
    fn kill_by_proof(&self) -> Result<(), String> {
        let mut ids = self.ids();
        if let Some(main) = self.studio() {
            sign_in::wait(main);
            // What it started meanwhile, looked for while it lives: a dead one's can't be found.
            if let Some(snap) = sys::snapshot() {
                let mut tree = Tree { children: self.state().children.clone(), ..Tree::new(main) };
                tree.look(&snap, |id| sys::kind(id, &self.program));
                ids = tree.ids();
            }
        }
        let end = Instant::now() + ANSWER_LIMIT;
        loop {
            let main = self.studio();
            let kill = |i: Id| if Some(i) == main { sys::kill_proven(i) } else { sys::kill_child(i, &self.program) };
            let left: Vec<Id> = ids.iter().copied().filter(|i| kill(*i) != Verdict::Gone).collect();
            match left.first() {
                None => return Ok(()),
                Some(id) if Instant::now() >= end => return Err(format!("gate can't end process {}", id.pid)),
                Some(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}

impl Job {
    fn studio(&self) -> Id {
        self.0.studio().unwrap_or(Id { pid: 0, created: 0 })
    }

    pub fn pid(&self) -> u32 {
        self.studio().pid
    }

    /// The Studio's start time, in microseconds since 1970.
    pub fn created(&self) -> u64 {
        self.studio().created
    }

    /// The key of its record.
    pub fn key(&self) -> &str {
        &self.0.key
    }

    /// Right now, not as of the last report. A pid that can't be read counts as alive.
    pub fn is_alive(&self) -> bool {
        sys::prove(self.studio()) != Verdict::Gone
    }

    /// The Studio and everything it started that still runs.
    pub fn processes(&self) -> Vec<u32> {
        self.0.ids().into_iter().filter(|i| sys::prove(*i) != Verdict::Gone).map(|i| i.pid).collect()
    }

    /// Each process's memory in bytes; one that ends meanwhile is left out.
    pub fn memory(&self) -> Vec<(u32, u64)> {
        self.processes().into_iter().filter_map(|p| Some((p, sys::footprint(p)?))).collect()
    }

    pub fn cpu_time(&self) -> Duration {
        self.processes().into_iter().filter_map(sys::cpu_time).sum()
    }

    /// What the holder said about a dead Studio, waiting for it at most once.
    fn ended(&self) -> Option<(Option<u32>, u64)> {
        if self.is_alive() {
            return None;
        }
        let limit = if std::mem::replace(&mut self.0.state().waited, true) { Duration::ZERO } else { REPORT_LIMIT };
        self.0.until(limit, |st| st.ended)
    }

    /// `None` while it lives, and when macOS doesn't tell (route B, unless gate killed it).
    pub fn exit_code(&self) -> Option<u32> {
        self.ended()?.0
    }

    pub fn exit_time(&self) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_micros(self.ended()?.1))
    }

    /// Waits for the Studio to end; its exit code, if it did and that is known.
    pub fn wait(&self, timeout: Duration) -> Option<u32> {
        let until = Instant::now() + timeout;
        while self.is_alive() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            // Told of its exit, it can still look alive for a moment.
            if sys::wait_exit(self.pid(), left) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        self.exit_code()
    }

    /// Why the holder killed it on its own account.
    pub fn ended_why(&self) -> Option<String> {
        if !self.is_alive() {
            let _ = self.ended();
        }
        self.0.state().why.clone()
    }

    /// How often its window showed: while it started, and after.
    pub fn shown(&self) -> (u32, u32) {
        let st = self.0.state();
        (st.shown_starting, st.shown.saturating_sub(st.shown_starting))
    }

    /// Another Studio that runs, or ran, under this one: not gate's.
    pub fn another(&self) -> Option<u32> {
        self.0.state().another
    }

    /// Ends the Studio and everything it started that is gate's.
    pub fn kill(&self) -> Result<(), String> {
        match self.0.ask(Ask::Kill, self.0.kill_limit()) {
            Ok(_) => Ok(()),
            Err(_) => self.0.kill_by_proof(),
        }
    }

    /// Ends one of its processes; any other is refused.
    pub fn kill_process(&self, pid: u32) -> Result<(), String> {
        self.0.ask(Ask::KillProcess { pid }, ANSWER_LIMIT).map(|_| ())
    }

    /// Leaves the Studio running for the next serve ([`adopt`]).
    pub fn hand_off(&self) -> Result<(), String> {
        self.0.ask(Ask::HandOff, ANSWER_LIMIT)?;
        self.0.state().handed_over = true;
        Ok(())
    }

    /// Undoes [`Job::hand_off`].
    pub fn take_back(&self) -> Result<(), String> {
        self.0.ask(Ask::TakeBack, ANSWER_LIMIT)?;
        self.0.state().handed_over = false;
        Ok(())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.0.state().handed_over {
            return;
        }
        // End-of-file: the holder kills the Studio and ends. One that hangs gets 2 s more
        // than a sign-in may take.
        let _ = self.0.sock.shutdown(Shutdown::Both);
        let inner = self.0.clone();
        let check = move || {
            let end = Instant::now() + inner.kill_limit();
            while !inner.state().holder_gone && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(50));
            }
            if !inner.state().holder_gone {
                let _ = inner.kill_by_proof();
            }
        };
        let _ = std::thread::Builder::new().name("studio-drop".into()).spawn(check);
    }
}

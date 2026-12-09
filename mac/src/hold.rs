//! The holder, `gate __hold`: one process per Studio that does what a job object does on Windows
//! (design sections 2, 3, 5 and 6).
//!
//! Two threads. The **main thread** starts the Studio and then only hides it: it is the one that
//! talks to AppKit, whose calls may hang. The **guard thread** ([`Guard`]) does everything that
//! must not: both ties to serve, the handover, the process tree, the memory cap, the record, and
//! the kill. Only the guard ends the process.

use crate::file_lock;
use crate::hide::{self, Hide, Shown};
use crate::launch::{self, Failed};
use crate::record::{self, Handover, Id, Record, Verdict};
use crate::route;
use crate::screen::{self, Screen};
use crate::sys::{self, Event, Kq};
use crate::tree::Tree;
use crate::wire::{self, Ask, Asked, Exit, Life, Lost, Say, Start, Why, WIRE};
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Between walks of the process tree, in milliseconds.
const TICK: u64 = 500;
/// A connection that doesn't say who it is for this long is closed.
const STRANGER_MS: u64 = 5_000;
/// How long the kill goes on before it is left to the next sweep.
const KILL_LIMIT_MS: u64 = 30_000;
/// The longest line anyone may send.
const MAX_LINE: usize = 1 << 20;

/// Tags of what the guard reads from.
const DOOR: u64 = 0;
const FIRST_CONN: u64 = 1;

/// Tests only, for a program that isn't an app: stop right before the pid is written down.
const STOP_ENV: &str = "GATE_HOLD_STOP";
/// Tests only: seconds a handed-over Studio waits.
const HANDOVER_ENV: &str = "GATE_HOLD_HANDOVER_SECS";

/// What both threads share.
struct Shared {
    kq: Kq,
    inbox: Mutex<Vec<Note>>,
    /// The processes whose windows are hidden.
    ids: Mutex<Vec<Id>>,
    /// When the main thread last finished a look.
    last_look: AtomicU64,
}

/// Main thread to guard.
enum Note {
    Launched(Result<Id, Failed>),
    Shown(Shown),
    WontHide,
    Hung,
    PowerOff,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn tell(&self, n: Note) {
        locked(&self.inbox).push(n);
        self.kq.wake();
    }
}

fn leave(code: i32) -> ! {
    // Not exit(): the main thread may be stuck in AppKit, and nothing here needs tidying.
    unsafe { libc::_exit(code) }
}

/// `gate __hold`. `version` is gate's; returns only if it starts nothing.
pub fn run(version: &str) -> i32 {
    // A holder half broken is worse than none: serve sees it end and kills by proof.
    std::panic::set_hook(Box::new(|_| leave(101)));
    unsafe {
        libc::setsid();
        for s in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGPIPE] {
            libc::signal(s, libc::SIG_IGN);
        }
    }
    let Some(mut sock) = take_socket() else {
        eprintln!("gate __hold is started by gate serve, not by hand");
        return 1;
    };
    let Some(asked) = read_start(&mut sock) else { return 1 };
    let id = asked.id;
    match prepare(version, asked.ask, sock.try_clone().ok(), id) {
        Ok((guard, shared, start, at)) => {
            drop(sock); // the guard has its own, and a second one would hide that it let go
            hold(guard, shared, start, at)
        }
        Err(why) => {
            let _ = send(&mut sock, &Say::No { id, why });
            1
        }
    }
}

/// Serve's end comes as stdin, which then becomes `/dev/null`.
fn take_socket() -> Option<UnixStream> {
    let (mut uid, mut gid) = (0, 0);
    unsafe {
        if libc::getpeereid(0, &mut uid, &mut gid) != 0 || uid != libc::geteuid() {
            return None;
        }
        let fd = libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3);
        if fd < 0 {
            return None;
        }
        let sock = UnixStream::from(OwnedFd::from_raw_fd(fd));
        let null = File::options().read(true).write(true).open("/dev/null").ok()?;
        (libc::dup2(null.as_raw_fd(), 0) == 0).then_some(sock)
    }
}

/// The first line, without reading past it.
fn read_start(sock: &mut UnixStream) -> Option<Asked> {
    sock.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut line = Vec::new();
    let mut b = [0u8];
    while line.len() < MAX_LINE {
        match sock.read(&mut b) {
            Ok(1) if b[0] == b'\n' => return serde_json::from_slice(&line).ok(),
            Ok(1) => line.push(b[0]),
            _ => return None,
        }
    }
    None
}

fn send(sock: &mut UnixStream, say: &Say) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(say)?;
    line.push(b'\n');
    sock.write_all(&line)
}

/// Everything before the Studio: the checks, the lock, then the record.
fn prepare(version: &str, ask: Ask, sock: Option<UnixStream>, ask_id: u64) -> Result<(Guard, Arc<Shared>, Start, u64), String> {
    let Ask::Start(start) = ask else { return Err("the first message must be start".into()) };
    let mut start = *start;
    if start.v != WIRE || start.version != version {
        return Err(format!(
            "this gate is {version}, the running serve {}: gate was replaced meanwhile. Restart gate serve.",
            start.version
        ));
    }
    if !record::is_key(&start.key) || !start.dir.is_absolute() {
        return Err("a bad key or record folder".into());
    }
    start.exe = start.exe.canonicalize().map_err(|e| format!("can't find {}: {e}", start.exe.display()))?;
    route::check(&start.exe)?;
    if !screen::has_desktop() {
        return Err("gate serve isn't running in a logged-in desktop session (is it over SSH?), so it can't start a \
                    Studio. Start it from a terminal on the Mac's own screen."
            .into());
    }
    let io = |e: std::io::Error| format!("the Studio's holder can't start: {e}");
    let sock = sock.ok_or("the Studio's holder can't start")?;
    sock.set_nonblocking(true).map_err(io)?;
    let kq = Kq::new().map_err(io)?;
    kq.watch_signal(libc::SIGTERM).map_err(io)?;
    kq.watch_read(sock.as_raw_fd(), FIRST_CONN).map_err(io)?;
    let shared = Arc::new(Shared {
        kq,
        inbox: Mutex::default(),
        ids: Mutex::default(),
        last_look: AtomicU64::new(0),
    });

    std::fs::create_dir_all(&start.dir).map_err(|e| format!("can't make {}: {e}", start.dir.display()))?;
    let lock = sys::try_lock(&record::lock_path(&start.dir, &start.key))?.ok_or("its record is locked already")?;
    let at = sys::now_us();
    let record = Record {
        v: record::VERSION,
        key: start.key.clone(),
        copy: start.copy.clone(),
        file: start.file.clone(),
        at,
        route: start.route,
        exe: Some(start.exe.clone()),
        pid: None,
        created: None,
        children: Vec::new(),
        holder: sys::me().ok_or("the holder can't read its own start time")?,
        handover: None,
    };
    if let Err(e) = record::write(&start.dir, &record) {
        record::remove(&start.dir, &start.key);
        return Err(e);
    }
    let handover_ms = std::env::var(HANDOVER_ENV).ok().and_then(|s| s.parse::<u64>().ok()).map_or(wire::HANDOVER_MS, |s| s * 1000);
    let now = sys::awake_ms();
    let guard = Guard {
        shared: shared.clone(),
        life: Life::new(start.serve, FIRST_CONN),
        serve_conn: FIRST_CONN,
        conns: vec![Conn::new(FIRST_CONN, sock, now)],
        next_tag: FIRST_CONN + 1,
        door: None,
        start: start.clone(),
        ask_id,
        record,
        _lock: lock,
        tree: None,
        program: start.exe.file_name().unwrap_or_default().to_string_lossy().into_owned(),
        another: None,
        ended: false,
        dying: None,
        released: false,
        shown: 0,
        shown_starting: 0,
        kill_asks: Vec::new(),
        handover_ms,
        last_tick: now,
    };
    Ok((guard, shared, start, at))
}

/// The main thread from here on.
fn hold(guard: Guard, shared: Arc<Shared>, start: Start, at: u64) -> ! {
    let tell = shared.clone();
    let _power = screen::on_power_off(move || tell.tell(Note::PowerOff));
    if std::thread::Builder::new().name("guard".into()).spawn(move || guard.run()).is_err() {
        record::remove(&start.dir, &start.key);
        leave(1);
    }
    let launched = launch::start(&start, at);
    let ok = launched.is_ok();
    if let Ok(id) = &launched {
        *locked(&shared.ids) = vec![*id];
    }
    shared.last_look.store(sys::awake_ms(), Ordering::SeqCst);
    shared.tell(Note::Launched(launched));
    if !ok {
        loop {
            std::thread::park(); // the guard ends the process
        }
    }
    let screen = Screen::new(&start.exe);
    let mut hide = Hide::new(sys::awake_ms());
    let mut read_log = 0;
    loop {
        objc2::rc::autoreleasepool(|_| {
            let ids = locked(&shared.ids).clone();
            let look = screen.look(&ids);
            let step = hide.step(sys::awake_ms(), look);
            if step.hide {
                screen.hide(&ids);
            }
            let now = sys::awake_ms();
            shared.last_look.store(now, Ordering::SeqCst);
            if let Some(s) = step.shown {
                shared.tell(Note::Shown(s));
            }
            // While it shows, its log tells once a second whether that is the box nothing hides; before
            // any kill too, since that is the better reason.
            if look.showing() && (step.kill || now.saturating_sub(read_log) >= 1000) {
                read_log = now;
                if ids.first().is_some_and(|id| crate::sign_in::at_box(id.pid)) {
                    shared.tell(Note::Hung);
                }
            }
            if step.kill {
                shared.tell(Note::WontHide);
            }
            screen::turn(Duration::from_millis(hide.pace(now)));
        });
    }
}

/// A connection to a serve, or to whoever says it is one.
struct Conn {
    tag: u64,
    sock: UnixStream,
    input: Vec<u8>,
    /// What hasn't gone out yet: a serve that doesn't read never blocks the guard.
    output: Vec<u8>,
    since: u64,
}

impl Conn {
    fn new(tag: u64, sock: UnixStream, since: u64) -> Conn {
        Conn { tag, sock, input: Vec::new(), output: Vec::new(), since }
    }

    fn say(&mut self, say: &Say) {
        if let Ok(line) = serde_json::to_vec(say) {
            self.output.extend(line);
            self.output.push(b'\n');
        }
        self.flush();
    }

    fn flush(&mut self) {
        while !self.output.is_empty() {
            match self.sock.write(&self.output) {
                Ok(n) if n > 0 => drop(self.output.drain(..n)),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                // Broken: end-of-file says so where it matters.
                _ => return self.output.clear(),
            }
        }
    }

    /// Reads what there is; true at end-of-file.
    fn read(&mut self) -> bool {
        let mut buf = [0u8; 4096];
        loop {
            match self.sock.read(&mut buf) {
                Ok(0) => return true,
                Ok(n) => self.input.extend(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return false,
                Err(_) => return true,
            }
            if self.input.len() > MAX_LINE {
                return true;
            }
        }
    }

    fn line(&mut self) -> Option<Vec<u8>> {
        let end = self.input.iter().position(|b| *b == b'\n')?;
        Some(self.input.drain(..=end).collect())
    }
}

struct Guard {
    shared: Arc<Shared>,
    life: Life,
    serve_conn: u64,
    conns: Vec<Conn>,
    next_tag: u64,
    /// The named socket, while handed over.
    door: Option<(UnixListener, PathBuf)>,
    start: Start,
    /// The start request's id, for its answer.
    ask_id: u64,
    record: Record,
    _lock: File,
    /// Set once the Studio has started.
    tree: Option<Tree>,
    /// What its program is called.
    program: String,
    /// Another Studio was seen under it (the first one's pid).
    another: Option<u32>,
    /// The Studio died by itself.
    ended: bool,
    /// Why it must be killed, and since when.
    dying: Option<(Why, u64)>,
    /// It runs: until then it can't have signed in.
    released: bool,
    /// Its window's shows so far, and those of them while it started.
    shown: u32,
    shown_starting: u32,
    /// Kill requests, answered once everything is dead.
    kill_asks: Vec<u64>,
    handover_ms: u64,
    last_tick: u64,
}

impl Guard {
    fn run(mut self) -> ! {
        self.watch_serve();
        let mut next = sys::awake_ms();
        loop {
            let now = sys::awake_ms();
            if now >= next {
                self.tick(now);
                next = now + TICK;
            }
            for c in &mut self.conns {
                c.flush();
            }
            if self.tree.is_some() {
                match self.dying {
                    Some((why, since)) if self.ended || self.sign_in_left(why, since) == 0 => self.finish(Some(why)),
                    // Looked at again below, every tick at least.
                    Some((why, since)) => next = next.min(now + self.sign_in_left(why, since).div_ceil(1000).max(1)),
                    None if self.ended => self.finish(None),
                    None => {}
                }
            } else if let Some((_, since)) = self.dying {
                // The main thread is still starting it, and will tell. If it never does, the
                // record without a pid is the next sweep's.
                if now.saturating_sub(since) > route::OPEN_LIMIT.as_millis() as u64 + 5_000 {
                    leave(1);
                }
            }
            let wait = next.saturating_sub(sys::awake_ms()).max(1);
            for e in self.shared.kq.wait(Duration::from_millis(wait)) {
                match e {
                    Event::Read(DOOR) => self.accept(),
                    Event::Read(tag) => self.read(tag),
                    Event::Exit(pid) => self.exited(pid),
                    Event::Signal(_) => self.die(Why::Terminated),
                    Event::Wake => {}
                }
            }
            let notes = std::mem::take(&mut *locked(&self.shared.inbox));
            for n in notes {
                match n {
                    Note::Launched(Ok(id)) => self.launched(id),
                    Note::Launched(Err(f)) => self.launch_failed(f),
                    Note::Shown(s) => {
                        self.shown = s.total;
                        if s.booting {
                            self.shown_starting = s.total;
                        }
                        self.say(Say::Shown { total: s.total, booting: s.booting });
                    }
                    Note::WontHide => self.die(Why::Shown),
                    Note::Hung => self.die(Why::Hung),
                    Note::PowerOff => {
                        // Over any reason that waits.
                        self.die(Why::PowerOff);
                        self.dying = self.dying.map(|(_, since)| (Why::PowerOff, since));
                    },
                }
            }
        }
    }

    fn die(&mut self, why: Why) {
        if self.dying.is_none() {
            self.dying = Some((why, sys::awake_ms()));
        }
    }

    /// How much longer the kill waits, so that Studio doesn't lose the person's sign-in
    /// (microseconds). Not at a logout, which would wait too.
    fn sign_in_left(&self, why: Why, since: u64) -> u64 {
        match &self.tree {
            Some(t) if self.released && why != Why::PowerOff && crate::sign_in::matters(&self.start.exe) => crate::sign_in::left_now(t.main, since),
            _ => 0,
        }
    }

    fn lost(&mut self, what: Lost) {
        if let Some(why) = self.life.lost(what) {
            self.die(why);
        }
    }

    fn say(&mut self, say: Say) {
        let tag = self.serve_conn;
        self.say_to(tag, say);
    }

    fn say_to(&mut self, tag: u64, say: Say) {
        if let Some(c) = self.conns.iter_mut().find(|c| c.tag == tag) {
            c.say(&say);
        }
    }

    fn save(&self) -> Result<(), String> {
        record::write(&self.start.dir, &self.record)
    }

    // --- starting ---

    fn launched(&mut self, id: Id) {
        if std::env::var_os(STOP_ENV).is_some() && route::app_of(&self.start.exe).is_none() {
            unsafe { libc::raise(libc::SIGSTOP) };
        }
        self.tree = Some(Tree::new(id));
        self.record.set_main(Some(id));
        if self.save().is_err() {
            self.say(Say::No { id: self.ask_id, why: Why::NoRecord.text().unwrap_or_default() });
            return self.die(Why::NoRecord);
        }
        if self.dying.is_some() {
            return;
        }
        match self.shared.kq.watch_exit(id.pid) {
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => self.ended = true,
            // Without the watch the walk notices, half a second later.
            _ => self.ended = sys::prove(id) == Verdict::Gone,
        }
        self.released = true;
        launch::release(self.start.route, id);
        self.say(Say::Started { id: self.ask_id, studio: id });
    }

    fn launch_failed(&mut self, f: Failed) -> ! {
        if !f.maybe_later {
            record::remove(&self.start.dir, &self.start.key);
        }
        self.say(Say::No { id: self.ask_id, why: f.why });
        self.flush_all();
        leave(1)
    }

    // --- serve ---

    fn watch_serve(&mut self) {
        let serve = self.life.serve();
        let gone = match self.shared.kq.watch_exit(serve.pid) {
            Err(e) if e.raw_os_error() == Some(libc::ESRCH) => true,
            // One that died before the watch: its pid is free, or someone else's.
            _ => sys::prove(serve) == Verdict::Gone,
        };
        if gone {
            self.lost(Lost::Exit { serve });
        }
    }

    fn exited(&mut self, pid: u32) {
        if self.tree.as_ref().is_some_and(|t| t.main.pid == pid) {
            self.ended = true;
        } else if self.life.serve().pid == pid {
            // Not checked again: for a moment a dying process still looks alive.
            self.lost(Lost::Exit { serve: self.life.serve() });
        }
    }

    fn accept(&mut self) {
        let Some((door, _)) = &self.door else { return };
        while let Ok((sock, _)) = door.accept() {
            let tag = self.next_tag;
            self.next_tag += 1;
            if sock.set_nonblocking(true).is_ok() && self.shared.kq.watch_read(sock.as_raw_fd(), tag).is_ok() {
                self.conns.push(Conn::new(tag, sock, sys::awake_ms()));
            }
        }
    }

    fn read(&mut self, tag: u64) {
        let Some(c) = self.conns.iter_mut().find(|c| c.tag == tag) else { return };
        let eof = c.read();
        let mut lines = Vec::new();
        while let Some(l) = c.line() {
            lines.push(l);
        }
        for l in lines {
            match serde_json::from_slice::<Asked>(&l) {
                Ok(a) => self.asked(tag, a),
                Err(e) => self.say_to(tag, Say::No { id: 0, why: format!("not a message this holder knows: {e}") }),
            }
        }
        if eof {
            self.conns.retain(|c| c.tag != tag);
            self.lost(Lost::Eof { conn: tag });
        }
    }

    fn asked(&mut self, tag: u64, a: Asked) {
        let id = a.id;
        let done = match a.ask {
            Ask::Adopt { v, token, serve } => self.adopt(tag, id, v, &token, serve),
            _ if tag != self.serve_conn => Err("only adopt is for strangers".into()),
            Ask::Start(_) => Err("it is started already".into()),
            Ask::Kill => {
                self.kill_asks.push(id);
                return self.die(Why::Asked);
            }
            Ask::KillProcess { pid } => self.kill_process(pid).map(|()| Say::Ok { id }),
            Ask::HandOff => self.hand_off().map(|()| Say::Ok { id }),
            Ask::TakeBack => self.take_back(tag).map(|()| Say::Ok { id }),
        };
        let refused = done.is_err();
        self.say_to(tag, done.unwrap_or_else(|why| Say::No { id, why }));
        if refused && tag != self.serve_conn {
            self.conns.retain(|c| c.tag != tag);
        }
    }

    fn kill_process(&mut self, pid: u32) -> Result<(), String> {
        self.walk();
        let id = self.tree.as_ref().and_then(|t| t.holds(pid)).ok_or_else(|| format!("process {pid} isn't one of this Studio's; not killed"))?;
        let main = self.tree.as_ref().is_some_and(|t| t.main == id);
        if main {
            self.die(Why::Asked);
            return Ok(());
        }
        match sys::kill_child(id, &self.program) {
            Verdict::Unknown => Err(format!("gate can't prove process {pid} is this Studio's")),
            _ => Ok(()),
        }
    }

    fn hand_off(&mut self) -> Result<(), String> {
        let token = sys::random_hex(16);
        self.life.hand_off(token.clone(), sys::awake_ms() + self.handover_ms)?;
        let open = || -> Result<(UnixListener, PathBuf), String> {
            let path = wire::socket_path(&sys::user_temp(), &sys::random_hex(4))?;
            let io = |e: std::io::Error| format!("can't open {}: {e}", path.display());
            let door = UnixListener::bind(&path).map_err(io)?;
            let ready = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                .and_then(|()| door.set_nonblocking(true))
                .and_then(|()| self.shared.kq.watch_read(door.as_raw_fd(), DOOR));
            if let Err(e) = ready {
                let _ = std::fs::remove_file(&path);
                return Err(io(e));
            }
            Ok((door, path))
        };
        let opened = open();
        let result = opened.and_then(|(door, path)| {
            self.record.handover = Some(Handover { socket: path.clone(), token });
            self.door = Some((door, path));
            self.save()
        });
        if result.is_err() {
            let _ = self.life.take_back(self.serve_conn);
            self.close_door();
        }
        result
    }

    fn take_back(&mut self, tag: u64) -> Result<(), String> {
        self.life.take_back(tag)?;
        self.close_door();
        self.watch_serve();
        Ok(())
    }

    fn adopt(&mut self, tag: u64, id: u64, v: u32, token: &str, serve: Id) -> Result<Say, String> {
        self.life.adopt(v, token, serve, tag)?;
        self.conns.retain(|c| c.tag == tag);
        self.serve_conn = tag;
        self.close_door();
        self.watch_serve();
        self.walk();
        let tree = self.tree.as_ref().ok_or("it has no Studio")?;
        Ok(Say::Adopted { id, studio: tree.main, children: tree.children.clone(), shown: self.shown, shown_starting: self.shown_starting, another: self.another })
    }

    fn close_door(&mut self) {
        if let Some((_, path)) = self.door.take() {
            let _ = std::fs::remove_file(path);
        }
        if self.record.handover.take().is_some() {
            let _ = self.save();
        }
    }

    // --- watching ---

    fn tick(&mut self, now: u64) {
        let serve_conn = self.serve_conn;
        self.conns.retain(|c| c.tag == serve_conn || now.saturating_sub(c.since) < STRANGER_MS);
        if let Some(why) = self.life.tick(now) {
            self.die(why);
        }
        let last = std::mem::replace(&mut self.last_tick, now);
        let Some(main) = self.tree.as_ref().map(|t| t.main) else { return };
        self.walk();
        if sys::prove(main) == Verdict::Gone {
            self.ended = true;
        }
        self.check_memory();
        if now.saturating_sub(last) > hide::UNWATCHED / 2 {
            // This thread didn't run either (the holder was stopped): the main one gets its turn.
            self.shared.last_look.store(now, Ordering::SeqCst);
        } else if now.saturating_sub(self.shared.last_look.load(Ordering::SeqCst)) > hide::UNWATCHED {
            self.die(Why::Unwatched);
        }
    }

    /// Brings the tree up to date, everywhere it is kept.
    fn walk(&mut self) {
        let (Some(tree), Some(snap)) = (&mut self.tree, sys::snapshot()) else { return };
        let before = std::mem::take(&mut tree.studios);
        let changed = tree.look(&snap, |id| sys::kind(id, &self.program));
        // Seen twice: what was only just forked still looks like a Studio.
        let another = tree.studios.iter().find(|s| before.contains(s)).map(|s| s.pid);
        if changed {
            let children = tree.children.clone();
            *locked(&self.shared.ids) = tree.ids();
            self.record.children = children.clone();
            let _ = self.save();
            self.say(Say::Tree { children });
        }
        if let (Some(pid), None) = (another, self.another) {
            self.another = another;
            self.say(Say::Another { pid });
        }
    }

    /// A process over the cap goes, as on Windows; if it is the Studio, all of it.
    fn check_memory(&mut self) {
        let (Some(cap_mb), Some(tree)) = (self.start.memory_cap_mb, &self.tree) else { return };
        let over = |id: &&Id| sys::footprint(id.pid).is_some_and(|b| b > cap_mb * 1024 * 1024);
        let main = tree.main;
        let over: Vec<Id> = tree.ids().iter().filter(over).copied().collect();
        for id in over {
            if id == main {
                self.die(Why::Memory { cap_mb });
            } else {
                sys::kill_child(id, &self.program);
            }
        }
    }

    // --- the end ---

    /// Kills everything, reports, tidies and ends the holder. `why` is `None` when the Studio died
    /// by itself.
    fn finish(&mut self, why: Option<Why>) -> ! {
        let Some(mut tree) = self.tree.take() else { leave(1) };
        let (main, route) = (tree.main, self.start.route);
        if let Some(why) = why.and_then(Why::text) {
            self.say(Say::Dying { why });
        }
        let mut at = None;
        if why.is_none() {
            at = Some(sys::now_us());
            let code = wire::exit_code(self.exit_of(main), false);
            self.say(Say::Ended { code, at: sys::now_us(), why: None });
        }
        let began = sys::awake_ms();
        let clean = loop {
            // Looked at while the Studio still lives: a dead one's children can't be found. Never
            // its process group: the person's Studio may be in it (`tree`).
            let listed = sys::snapshot().map(|s| tree.look(&s, |id| sys::kind(id, &self.program))).is_some();
            if route.is_parent() {
                // Our own child, not reaped yet: no one else can have its pid.
                unsafe { libc::kill(main.pid as i32, libc::SIGKILL) };
            } else {
                sys::kill_proven(main);
            }
            for c in &tree.children {
                sys::kill_child(*c, &self.program);
            }
            let dead = sys::prove(main) == Verdict::Gone;
            if dead && at.is_none() {
                at = Some(sys::now_us());
            }
            if dead && listed && tree.children.is_empty() {
                break true;
            }
            let spent = sys::awake_ms().saturating_sub(began);
            if spent > KILL_LIMIT_MS {
                break false;
            }
            std::thread::sleep(Duration::from_millis(if spent < 1000 { 10 } else { 100 }));
        };
        // Before serve hears of the end and may start the next one.
        if let (true, Some(f)) = (clean, &self.start.file) {
            file_lock::clear(&self.start.dir, Some(&self.start.key), f);
        }
        if let Some(why) = why {
            let code = wire::exit_code(self.exit_of(main), true);
            self.say(Say::Ended { code, at: at.unwrap_or_else(sys::now_us), why: why.text() });
        }
        for id in std::mem::take(&mut self.kill_asks) {
            let say = if clean { Say::Ok { id } } else { Say::No { id, why: "some of its processes won't die".into() } };
            self.say(say);
        }
        if route.is_parent() {
            unsafe { libc::waitpid(main.pid as i32, std::ptr::null_mut(), libc::WNOHANG) };
        }
        self.close_door();
        if clean {
            record::remove(&self.start.dir, &self.start.key);
        } else {
            self.record.children = tree.children;
            let _ = self.save();
        }
        self.flush_all();
        leave(0)
    }

    /// How the Studio ended, without reaping it.
    fn exit_of(&self, main: Id) -> Exit {
        const CLD_EXITED: i32 = 1; // <sys/signal.h>; not in libc for macOS
        if !self.start.route.is_parent() {
            return Exit::Unknown;
        }
        // Told of its exit a moment before it can be waited for.
        for _ in 0..100 {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let flags = libc::WEXITED | libc::WNOWAIT | libc::WNOHANG;
            let r = unsafe { libc::waitid(libc::P_PID, main.pid, &mut info, flags) };
            if r != 0 {
                return Exit::Unknown;
            }
            if info.si_pid != 0 {
                let status = info.si_status;
                return if info.si_code == CLD_EXITED { Exit::Code(status) } else { Exit::Signal(status) };
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Exit::Unknown
    }

    /// Gives the last words half a second to leave.
    fn flush_all(&mut self) {
        for _ in 0..50 {
            for c in &mut self.conns {
                c.flush();
            }
            if self.conns.iter().all(|c| c.output.is_empty()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

//! Between serve and a holder: the messages (one JSON object per line), and [`Life`], which
//! decides whether the holder's Studio may go on living (design sections 2 and 3).

use crate::record::Id;
use crate::route::Route;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The version of these messages. A serve refuses a holder that speaks another, and the other way
/// round; they meet only at a handover across an upgrade.
/// 2: a holder of 1 would also end the person's Studios under its own (`tree`), so it isn't adopted:
/// the sweep ends that holder, then judges what it had by today's rules.
pub const WIRE: u32 = 2;

/// In the Studio's environment, so one whose pid never reached the record can be found.
pub const KEY_ENV: &str = "GATE_STUDIO_KEY";

/// How long a handed-over Studio waits for the next serve, in milliseconds.
pub const HANDOVER_MS: u64 = 10 * 60 * 1000;

/// The longest path a Unix socket can have on macOS, without its final zero.
pub const MAX_SOCKET_PATH: usize = 103;

/// Serve to holder.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Asked {
    /// Echoed in the answer.
    pub id: u64,
    #[serde(flatten)]
    pub ask: Ask,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "camelCase")]
pub enum Ask {
    /// The first message, once.
    Start(Box<Start>),
    /// End the Studio and everything it started.
    Kill,
    /// End one process of its tree.
    KillProcess { pid: u32 },
    HandOff,
    TakeBack,
    /// The first message on a handed-over holder's socket.
    Adopt { v: u32, token: String, serve: Id },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Start {
    pub v: u32,
    /// Serve's gate version: the holder must be the same.
    pub version: String,
    pub key: String,
    pub dir: PathBuf,
    pub copy: Option<String>,
    pub file: Option<PathBuf>,
    pub exe: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub route: Route,
    pub memory_cap_mb: Option<u64>,
    pub serve: Id,
}

/// Holder to serve.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "say", rename_all = "camelCase")]
pub enum Say {
    // Answers.
    Ok { id: u64 },
    No { id: u64, why: String },
    Started { id: u64, studio: Id },
    Adopted {
        id: u64,
        studio: Id,
        children: Vec<Id>,
        shown: u32,
        /// Of those, while it started. A holder of gate 1.2.1 or older doesn't say.
        #[serde(default)]
        shown_starting: u32,
        another: Option<u32>,
    },
    // News.
    Tree { children: Vec<Id> },
    Shown { total: u32, booting: bool },
    /// Another Studio runs under this one (its pid), said once. It is left alone.
    Another { pid: u32 },
    /// The holder is about to kill the Studio on its own account.
    Dying { why: String },
    /// The Studio is dead. `at`: microseconds since 1970.
    Ended { code: Option<u32>, at: u64, why: Option<String> },
}

impl Say {
    /// The request this answers.
    pub fn answers(&self) -> Option<u64> {
        match self {
            Say::Ok { id } | Say::No { id, .. } | Say::Started { id, .. } | Say::Adopted { id, .. } => Some(*id),
            _ => None,
        }
    }
}

/// Why a holder kills its Studio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Serve asked.
    Asked,
    ServeGone,
    NobodyCame,
    /// The holder was told to end (SIGTERM).
    Terminated,
    Memory { cap_mb: u64 },
    Shown,
    /// Studio shows its box about a plugin that doesn't respond ([`crate::sign_in::hung`]).
    Hung,
    Unwatched,
    PowerOff,
    /// Its record couldn't be written.
    NoRecord,
    /// Serve's own reason: the holder died without a word, so serve kills what it left.
    HolderGone,
}

impl Why {
    /// For the person; `None` when serve asked, since it knows.
    pub fn text(self) -> Option<String> {
        Some(match self {
            Why::Asked => return None,
            Why::ServeGone => "gate serve ended".into(),
            Why::NobodyCame => "no gate serve took it over".into(),
            Why::Terminated => "its holder process (gate __hold) was told to quit".into(),
            Why::Memory { cap_mb } => format!("it used more than {cap_mb} MB of memory (processMemoryCapMb)"),
            Why::Shown => "its window wouldn't stay hidden".into(),
            Why::Hung => "a script ran for about 10 s without yielding (in gate test, a spec), so Studio showed its \"not responding\" box, which gate can't hide. Make it faster, or have it yield (task.wait()) now and then".into(),
            Why::Unwatched => "gate couldn't watch its window".into(),
            Why::PowerOff => "the Mac is logging out or shutting down".into(),
            Why::HolderGone => "its holder process (gate __hold) died".into(),
            Why::NoRecord => "gate couldn't write down that it started it".into(),
        })
    }
}

/// How a process ended, as far as can be known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
    /// Not the holder's child (route B): nobody but launchd is told.
    Unknown,
}

/// The exit code serve sees: 1 for one gate killed, as on Windows.
pub fn exit_code(exit: Exit, gate_killed: bool) -> Option<u32> {
    match exit {
        Exit::Code(c) => Some(c as u32),
        Exit::Signal(9) | Exit::Unknown if gate_killed => Some(1),
        Exit::Signal(s) => Some(128 + s as u32),
        Exit::Unknown => None,
    }
}

/// The socket of a handed-over holder: short, in the per-user temp folder.
pub fn socket_path(temp: &Path, hex8: &str) -> Result<PathBuf, String> {
    let p = temp.join(format!("gate-{hex8}.sock"));
    if p.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(format!("{} is too long for a socket", p.display()));
    }
    Ok(p)
}

/// Who a holder is tied to. Either tie to serve breaking means serve is gone: end-of-file on its
/// connection, or its process exiting. Times are milliseconds of awake time.
#[derive(Debug, Clone)]
pub struct Life {
    serve: Id,
    /// The connection serve is on.
    conn: u64,
    waiting: Option<Waiting>,
}

/// Handed over: both ties dropped until someone with the token comes.
#[derive(Debug, Clone)]
struct Waiting {
    token: String,
    until: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lost {
    Eof { conn: u64 },
    Exit { serve: Id },
}

impl Life {
    pub fn new(serve: Id, conn: u64) -> Life {
        Life { serve, conn, waiting: None }
    }

    pub fn serve(&self) -> Id {
        self.serve
    }

    /// A tie broke: the reason to kill the Studio, if it is one. A tie to an earlier serve, or one
    /// given up at a handover, isn't.
    pub fn lost(&self, what: Lost) -> Option<Why> {
        let ours = match what {
            Lost::Eof { conn } => conn == self.conn,
            Lost::Exit { serve } => serve == self.serve,
        };
        (ours && self.waiting.is_none()).then_some(Why::ServeGone)
    }

    /// Call it now and then: the handover's deadline.
    pub fn tick(&self, now: u64) -> Option<Why> {
        self.waiting.as_ref().is_some_and(|w| now >= w.until).then_some(Why::NobodyCame)
    }

    pub fn hand_off(&mut self, token: String, until: u64) -> Result<(), String> {
        if self.waiting.is_some() {
            return Err("it is already handed over".into());
        }
        self.waiting = Some(Waiting { token, until });
        Ok(())
    }

    /// Cancels the handover. The caller watches serve's exit again.
    pub fn take_back(&mut self, conn: u64) -> Result<(), String> {
        if conn != self.conn || self.waiting.is_none() {
            return Err("it isn't handed over by this serve".into());
        }
        self.waiting = None;
        Ok(())
    }

    /// The next serve, on a connection of its own.
    pub fn adopt(&mut self, v: u32, token: &str, serve: Id, conn: u64) -> Result<(), String> {
        if v != WIRE {
            return Err(format!("this holder speaks version {WIRE}, not {v}"));
        }
        match &self.waiting {
            None => Err("it isn't handed over, or another gate serve took it".into()),
            Some(w) if w.token != token => Err("wrong token".into()),
            Some(_) => {
                *self = Life::new(serve, conn);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVE: Id = Id { pid: 10, created: 1 };
    const NEXT: Id = Id { pid: 11, created: 2 };
    const EOF: Lost = Lost::Eof { conn: 1 };
    const EXIT: Lost = Lost::Exit { serve: SERVE };

    fn life() -> Life {
        Life::new(SERVE, 1)
    }

    fn handed() -> Life {
        let mut l = life();
        l.hand_off("tok".into(), 1000).unwrap();
        l
    }

    #[test]
    fn losing_serve_kills_unless_handed_over() {
        for lost in [EOF, EXIT] {
            assert_eq!(life().lost(lost), Some(Why::ServeGone), "{lost:?}");
            assert_eq!(handed().lost(lost), None, "{lost:?}");
        }
        let l = life();
        assert!(l.lost(EXIT).is_some() && l.lost(EOF).is_some(), "both");
        // Someone else's: another start time, a connection already replaced.
        assert_eq!(l.lost(Lost::Exit { serve: Id { created: 9, ..SERVE } }), None);
        assert_eq!(l.lost(Lost::Eof { conn: 7 }), None);
    }

    #[test]
    fn a_handover_nobody_takes_ends_at_its_deadline() {
        assert_eq!(life().tick(u64::MAX), None);
        let l = handed();
        assert_eq!(l.tick(999), None);
        assert_eq!(l.tick(1000), Some(Why::NobodyCame));
        let mut l = handed();
        l.adopt(WIRE, "tok", NEXT, 2).unwrap();
        assert_eq!(l.tick(1000), None);
    }

    #[test]
    fn a_second_adopter_or_wrong_token_is_refused() {
        assert!(life().adopt(WIRE, "tok", NEXT, 2).is_err(), "not handed over");
        let mut l = handed();
        assert!(l.adopt(WIRE, "other", NEXT, 2).is_err());
        assert!(l.adopt(WIRE, "", NEXT, 2).is_err());
        assert!(l.adopt(WIRE + 1, "tok", NEXT, 2).is_err());
        assert_eq!(l.serve(), SERVE);
        l.adopt(WIRE, "tok", NEXT, 2).unwrap();
        assert!(l.adopt(WIRE, "tok", Id { pid: 12, created: 3 }, 3).is_err());
        // Tied to the new serve both ways, and to the old one not at all.
        assert_eq!(l.serve(), NEXT);
        assert_eq!((l.lost(EOF), l.lost(EXIT)), (None, None));
        assert!(l.lost(Lost::Eof { conn: 2 }).is_some() && l.lost(Lost::Exit { serve: NEXT }).is_some());
        assert!(l.take_back(1).is_err(), "the old serve is too late");
    }

    #[test]
    fn take_back_ties_it_to_serve_again() {
        let mut l = handed();
        assert!(l.hand_off("again".into(), 2000).is_err());
        l.take_back(1).unwrap();
        assert!(l.lost(EOF).is_some() && l.lost(EXIT).is_some());
        assert_eq!(l.tick(u64::MAX), None);
        assert!(l.adopt(WIRE, "tok", NEXT, 2).is_err(), "the token is spent");
        assert!(l.take_back(1).is_err());
    }

    #[test]
    fn exit_codes_are_those_windows_gives() {
        for killed in [false, true] {
            assert_eq!(exit_code(Exit::Code(7), killed), Some(7));
            assert_eq!(exit_code(Exit::Signal(11), killed), Some(139));
        }
        assert_eq!(exit_code(Exit::Signal(9), true), Some(1));
        assert_eq!(exit_code(Exit::Signal(9), false), Some(137));
    }

    #[test]
    fn opened_by_launchd_the_exit_code_is_known_only_for_gates_own_kill() {
        assert_eq!(exit_code(Exit::Unknown, true), Some(1));
        assert_eq!(exit_code(Exit::Unknown, false), None);
    }

    #[test]
    fn messages_read_back() {
        let line = serde_json::to_string(&Asked { id: 3, ask: Ask::KillProcess { pid: 9 } }).unwrap();
        assert_eq!(line, r#"{"id":3,"ask":"killProcess","pid":9}"#);
        let start = Start {
            v: WIRE,
            version: "1.2.0".into(),
            key: "k".into(),
            dir: "/d".into(),
            copy: None,
            file: None,
            exe: "/e".into(),
            args: vec!["a\nb".into()],
            cwd: None,
            route: Route::Open,
            memory_cap_mb: Some(1),
            serve: SERVE,
        };
        for ask in [Ask::Kill, Ask::Adopt { v: WIRE, token: "t".into(), serve: NEXT }, Ask::Start(Box::new(start))] {
            let line = serde_json::to_string(&Asked { id: 1, ask }).unwrap();
            assert!(!line.contains('\n'));
            let back: Asked = serde_json::from_str(&line).unwrap();
            assert_eq!(serde_json::to_string(&back).unwrap(), line);
        }
        for say in [
            Say::Ok { id: 1 },
            Say::Started { id: 2, studio: SERVE },
            Say::Tree { children: vec![NEXT] },
            Say::Ended { code: None, at: 5, why: Why::Shown.text() },
        ] {
            let line = serde_json::to_string(&say).unwrap();
            assert_eq!(serde_json::from_str::<Say>(&line).unwrap(), say);
        }
    }

    #[test]
    fn a_socket_path_must_fit() {
        let p = Path::new("/var/folders/ab/cdefghijklmnopqrstuvwxyz0123456789/T");
        assert!(socket_path(p, "0123abcd").is_ok());
        assert!(socket_path(&p.join("x".repeat(60)), "0123abcd").is_err());
    }
}

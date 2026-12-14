//! Reading Roblox Studio's own logs, for `studios` (a hidden Studio at the sign-in page, the log
//! tail of a boot timeout) and `doctor` (is Studio signed in?).
//!
//! What the logs look like (Studio 0.750, PC, 12-13, from a thousand of them): one file per start,
//! `<version>_<UTC>_Studio_<id>_last.log`, its first lines naming the command line, so the place
//! file says which Studio wrote it ([`own`]). Every start logs `Authenticated : NO` and then
//! `LoginController::login with category 'Local'`, signed in or not: neither says anything. A
//! signed-in start goes on to `login [end][success]` and, once its place opens, `Authenticated :
//! YES`. A signed-out one shows its sign-in page and logs `[FLog::QuickSignInUtil]` lines (3 s in,
//! 20 s and more on a busy PC); older Studios logged `RBX::Studio::LoginDialog`. When the person
//! then signs in there, `login [end][success]` follows in the same log, so the last sign counts.
//!
//! The same log says whether a start still moves ([`steps`]) and whether Studio found its own files
//! ([`files_missing`]).
//!
//! **The QuickSignIn lines hold a live sign-in code and a private key.** No line of a log leaves
//! this module but through [`scrub`].

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What a Studio log says about its sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignIn {
    /// It signed in, and no sign-in page came after that.
    Yes,
    /// The sign-in page (or the older login dialog) showed, and no sign-in came after it.
    SignedOut,
    /// The last `Authenticated :` line says NO and nothing else is known: still starting.
    No,
    /// None of these lines.
    Unknown,
}

/// `[FLog::StudioTimingLog] Authenticated : YES`: NO at every start, YES once the place opens.
const AUTHENTICATED: &str = "Authenticated : ";
/// The login is through (`[FLog::StudioKeyEvents]`), some seconds before `Authenticated : YES`.
const LOGIN_DONE: &str = "login [end][success]";
/// Studio is signed out: its sign-in page asks for a code (`[FLog::QuickSignInUtil]`), or its
/// login dialog shows (as `gate_mac::sign_in::signed_out` reads it).
const SIGNED_OUT: [&str; 2] = ["FLog::QuickSignInUtil", "RBX::Studio::LoginDialog"];

/// What `log` (a Studio log's text) says about its sign-in. Pure.
pub fn sign_in_of(log: &str) -> SignIn {
    let out = SIGNED_OUT.iter().filter_map(|m| log.rfind(m)).max();
    let auth = log.rfind(AUTHENTICATED);
    let done = log.rfind(LOGIN_DONE).max(auth.filter(|at| log[at + AUTHENTICATED.len()..].starts_with("YES")));
    match (out, done) {
        (Some(o), d) if d.is_none_or(|d| o > d) => SignIn::SignedOut,
        // a NO after a sign-in: that Studio is starting over
        (_, Some(d)) if auth.is_none_or(|a| a <= d || log[a + AUTHENTICATED.len()..].starts_with("YES")) => SignIn::Yes,
        _ if auth.is_some() => SignIn::No,
        _ => SignIn::Unknown,
    }
}

/// How many different things `log` says: its lines without their times and without every word that
/// holds a digit, each counted once. A start that moves adds to it; a Studio that hangs only
/// repeats itself (its session heartbeat, every few seconds). Only up to where its place opened
/// (`Authenticated : YES`): from then on a Studio at work goes on saying new things, whether or not
/// the Gate plugin in it ever connects. Pure.
pub fn steps(log: &str) -> usize {
    let opened = log.find(&format!("{AUTHENTICATED}YES")).and_then(|at| log[at..].find('\n').map(|n| at + n));
    let log = &log[..opened.unwrap_or(log.len())];
    let what = |l: &str| l.find('[').map(|at| l[at..].split_whitespace().filter(|w| !w.contains(|c: char| c.is_ascii_digit())).collect::<Vec<_>>().join(" "));
    log.lines().filter_map(what).collect::<std::collections::HashSet<_>>().len()
}

/// Whether `log` says Studio didn't find its own files: what a broken own Studio folder looks like
/// (12-13: `[FLog::Error] Asset folder path .../content doesn't exist`, then only heartbeats).
/// Only about files under `gates`, gate's Studio folders. Pure.
pub fn files_missing(log: &str, gates: &Path) -> bool {
    let plain = |s: &str| s.replace('\\', "/").to_lowercase();
    let gates = plain(&gates.to_string_lossy());
    log.lines().filter(|l| l.contains("Asset folder path") && l.contains("doesn't exist")).any(|l| plain(l).contains(&gates))
}

/// When `log` says its Studio last signed in, in ms since 1970, if it still is signed in by the
/// end of it ([`sign_in_of`]). Pure.
fn signed_in_at(log: &str) -> Option<u64> {
    if sign_in_of(log) != SignIn::Yes {
        return None;
    }
    let yes = format!("{AUTHENTICATED}YES");
    log.lines().rev().filter(|l| l.contains(LOGIN_DONE) || l.contains(&yes)).find_map(line_ms)
}

/// The time a log line starts with (`2026-12-14T03:10:32.300Z,10.300547,...`), in ms since 1970.
fn line_ms(line: &str) -> Option<u64> {
    let t = line.split(',').next()?.trim();
    let ms: String = t.split_once('.').map_or("", |(_, f)| f).chars().take_while(char::is_ascii_digit).chain("000".chars()).take(3).collect();
    Some(crate::auth::parse_iso(t)? * 1000 + ms.parse::<u64>().ok()?)
}

fn ms_of(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Words of a line that holds, or may hold, a sign-in code, token or key (lower case).
const SECRET: [&str; 15] = [
    "quicksignin", "privatekey", "private key", "private_key", "access token", "accesstoken", "refresh token", "refreshtoken", "login code", "authticket", "roblosecurity", "authorization:", "bearer ", "cookie:", "\"code\"",
];

/// Whether `line` may hold a sign-in code, token or key.
fn secret(line: &str) -> bool {
    // JSON inside a JSON string comes with its quotes escaped
    let low = line.to_ascii_lowercase().replace('\\', "");
    // `code=ABCDEF`, `"code":"ABCDEF"`, `ticket=...`, `authToken: ...`; not `exit code=5` or `statusCode=401`
    let named = ["code", "ticket", "token"].iter().any(|k| {
        low.match_indices(k).any(|(at, _)| {
            let word = *k != "code" || !low[..at].ends_with(|c: char| c.is_ascii_alphanumeric());
            let rest = low[at + k.len()..].trim_start_matches(['"', '\'']).trim_start();
            let value = rest.strip_prefix(['=', ':']).map(|v| v.trim_start().trim_start_matches(['"', '\'']));
            let long = value.map_or(0, |v| v.chars().take_while(|c| !c.is_whitespace() && !"\"',;)}&".contains(*c)).count());
            word && long >= 4
        })
    });
    named || SECRET.iter().any(|w| low.contains(w))
}

/// `text`'s non-blank lines without those that may hold a sign-in code, token or key
/// ([`secret`]), nor what such a line ran on into (lines with no time of their own). Everything
/// gate prints or keeps of a Studio log goes through here.
pub fn scrub(text: &str) -> Vec<String> {
    scrub_from(text, false)
}

/// [`scrub`]; `within`: `text` may start inside what such a line ran on into.
fn scrub_from(text: &str, mut within: bool) -> Vec<String> {
    let mut out = vec![];
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        let timed = line_ms(l).is_some();
        if secret(l) {
            within = true;
        } else if timed || !within {
            within = false;
            out.push(l.to_string());
        }
    }
    out
}

/// Whose log it is, from its first lines.
#[derive(Debug, PartialEq, Eq)]
enum Whose {
    /// Its command line names the place file asked for.
    Own,
    /// Its command line names another file, or none.
    Other,
    /// No command line (yet).
    Untold,
}

/// How much of a log's start is read for its command line (it comes within the first 1 KB or so).
const HEAD: u64 = 16 * 1024;

/// Whether a log that starts with `head` is the Studio's started on the place `file`. Pure.
fn whose(head: &str, file: &Path) -> Whose {
    let plain = |s: &str| s.replace('/', "\\").replace("\\\\?\\", "").to_lowercase();
    let Some(line) = head.split_once("Command line:").and_then(|(_, rest)| rest.lines().map(str::trim).find(|l| !l.is_empty())) else {
        return Whose::Untold;
    };
    let (line, file) = (plain(line), plain(&file.to_string_lossy()));
    let edge = |c: Option<char>| c.is_none_or(|c| c == '"' || c.is_whitespace());
    let named = line.match_indices(&file).any(|(at, _)| edge(line[..at].chars().next_back()) && edge(line[at + file.len()..].chars().next()));
    if named { Whose::Own } else { Whose::Other }
}

fn text(path: &Path, from: u64, max: u64) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    f.seek(SeekFrom::Start(from)).ok()?;
    let mut buf = vec![];
    f.take(max).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// A Studio log in a folder (not the player's `_Player_` ones): when it was made and, as the
/// folder has it, last written (Windows may bring that up to date only once the file is closed).
struct Found {
    path: PathBuf,
    made: SystemTime,
    written: SystemTime,
}

fn logs_in(dir: &Path) -> Vec<Found> {
    let found = |e: std::fs::DirEntry| {
        let path = e.path();
        let log = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("log")) && !e.file_name().to_string_lossy().contains("_Player_");
        let m = log.then(|| e.metadata().ok()).flatten()?;
        let written = m.modified().ok()?;
        Some(Found { path, made: m.created().unwrap_or(written), written })
    };
    std::fs::read_dir(dir).map(|d| d.filter_map(Result::ok).filter_map(found).collect()).unwrap_or_default()
}

/// Clock grain between a launch gate timed and a file made after it.
const GRAIN: Duration = Duration::from_millis(100);

/// The log of the Studio started on the place `file` at `started`: the newest one made since then
/// whose command line names that file. Other Studios that start at the same time have their own.
pub fn own(dir: &Path, file: &Path, started: SystemTime) -> Option<PathBuf> {
    let since = started.checked_sub(GRAIN).unwrap_or(started);
    let mut all: Vec<Found> = logs_in(dir).into_iter().filter(|f| f.made >= since).collect();
    all.sort_by_key(|f| std::cmp::Reverse(f.made));
    all.into_iter().map(|f| f.path).find(|p| text(p, 0, HEAD).is_some_and(|t| whose(&t, file) == Whose::Own))
}

/// Read at most this much of a log: the sign-in lines come in its first few seconds.
const READ_MAX: u64 = 32 * 1024 * 1024;

/// A whole log's text.
pub fn read(path: &Path) -> Option<String> {
    text(path, 0, READ_MAX)
}

/// The last `n` lines ([`scrub`]bed) of the log of the Studio started on `file` since `since`:
/// its own ([`own`]), else the newest written since then that names no command line. Never the
/// log of another Studio. None when there is none.
pub fn tail(dir: &Path, file: &Path, since: SystemTime, n: usize) -> Option<(PathBuf, Vec<String>)> {
    const LAST: u64 = 64 * 1024;
    let path = own(dir, file, since).or_else(|| {
        let since = since.checked_sub(Duration::from_secs(2)).unwrap_or(since);
        let mut all: Vec<Found> = logs_in(dir).into_iter().filter(|f| f.written >= since).collect();
        all.sort_by_key(|f| std::cmp::Reverse(f.written));
        all.into_iter().map(|f| f.path).find(|p| text(p, 0, HEAD).is_some_and(|t| whose(&t, file) == Whose::Untold))
    })?;
    let from = std::fs::metadata(&path).ok()?.len().saturating_sub(LAST);
    let mut t = text(&path, from, u64::MAX)?;
    if from > 0 {
        // starts inside a line, which may be one to scrub
        t = t.split_once('\n').map(|(_, rest)| rest.to_string()).unwrap_or_default();
    }
    let lines = scrub_from(&t, from > 0);
    Some((path, lines[lines.len().saturating_sub(n)..].to_vec()))
}

/// Looks through the Studio logs for a sign-in later than a given time, reading only what is new
/// at each look.
#[derive(Default)]
pub struct Watch {
    /// How far each log was read.
    read: BTreeMap<PathBuf, u64>,
}

/// Logs not written since, as their folder has it, that are looked at all the same: one a Studio
/// still has open may say so (the person's, left at its sign-in page). The newest this many.
const OPEN_MAYBE: usize = 40;

impl Watch {
    /// Whether some Studio log (gate's or the person's) shows a sign-in at `since` or later that
    /// no sign-in page followed.
    pub fn signed_in_since(&mut self, dir: &Path, since: SystemTime) -> bool {
        /// A marker line cut by the last look is read again.
        const OVERLAP: u64 = 4096;
        let mut all = logs_in(dir);
        all.sort_by_key(|f| std::cmp::Reverse(f.made));
        let mut found = false;
        for (i, f) in all.into_iter().enumerate() {
            if i >= OPEN_MAYBE && f.written < since {
                continue;
            }
            let Ok(len) = std::fs::metadata(&f.path).map(|m| m.len()) else { continue };
            let was = self.read.get(&f.path).copied().unwrap_or(0);
            if len == was {
                continue;
            }
            let from = if len < was { 0 } else { was.saturating_sub(OVERLAP) };
            let Some(t) = text(&f.path, from, READ_MAX) else { continue };
            self.read.insert(f.path, len);
            found |= signed_in_at(&t).is_some_and(|at| at >= ms_of(since));
        }
        found
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Made-up log lines in the shape of Studio's. The code and key are invented.
    pub(crate) const START: &str = "2026-12-14T03:00:01.000Z,1.0,c218,6 [FLog::StudioTimingLog] Authenticated : NO\n\
        2026-12-14T03:00:02.000Z,2.0,c218,6,Info [FLog::LoginController] LoginController::login with category 'Local'\n";
    pub(crate) const PAGE: &str = "2026-12-14T03:00:04.100Z,4.1,c5e0,6,Info [FLog::QuickSignInUtil] QR Create: body={\"code\":\"MADEUP\",\"privateKey\":\"not-a-real-key\"}\n\
        2026-12-14T03:00:04.200Z,4.2,c3b8,6,Info [FLog::QuickSignInUtil] Starting awaitQuickSignIn via polling: code=MADEUP\n";
    pub(crate) const DONE: &str = "2026-12-14T03:00:09.500Z,9.5,c218,6,Info [FLog::StudioKeyEvents] login [end][success]\n";
    const YES: &str = "2026-12-14T03:00:12.000Z,12.0,c218,6 [FLog::StudioTimingLog] Authenticated : YES\n";

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gate-studio-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The first lines of the log of a Studio started on `file`.
    pub(crate) fn head(file: &Path) -> String {
        format!("[FLog::Output] terms\n2026-12-14T03:00:00.000Z,0.1,c218,6,Info [FLog::StudioMain] \n\nCommand line:\nC:\\x\\RobloxStudioBeta.exe {}\n\n", file.display())
    }

    #[test]
    fn sign_in_is_read_from_the_last_sign_in_the_log() {
        let of = |parts: &[&str]| sign_in_of(&parts.concat());
        assert_eq!(of(&["nothing"]), SignIn::Unknown);
        // every start says these two, signed in or not
        assert_eq!(of(&[START]), SignIn::No);
        assert_eq!(of(&[START, PAGE]), SignIn::SignedOut);
        assert_eq!(of(&[START, "x falling back to className: RBX::Studio::LoginDialog\n"]), SignIn::SignedOut);
        // signed in, before and after its place opened
        assert_eq!(of(&[START, DONE]), SignIn::Yes);
        assert_eq!(of(&[START, DONE, YES]), SignIn::Yes);
        // the person signed in at the page
        assert_eq!(of(&[START, PAGE, DONE]), SignIn::Yes);
        assert_eq!(of(&[START, DONE, YES, PAGE]), SignIn::SignedOut);
        // another QuickSignIn line alone will do
        assert_eq!(of(&[START, "a [FLog::QuickSignInUtil] something new\n"]), SignIn::SignedOut);
    }

    #[test]
    fn a_hanging_studio_says_nothing_new() {
        let beat = |n: u32| format!("2026-12-14T03:00:{n:02}.000Z,{n}.0,c218,6 [FLog::SessionL2ValidationHelper] onSessionHeartbeat sc{n} count {n}\n");
        let first = [START, DONE, &beat(10)].concat();
        let n = steps(&first);
        assert_eq!(n, 4);
        assert_eq!(steps(&[&first, &*beat(13), &*beat(16)].concat()), n, "heartbeats are no step");
        assert_eq!(steps(&[&first, &*beat(13), YES].concat()), n + 1);
        assert_eq!(steps(&[&first, YES, "x [FLog::Output] a plugin talks\n"].concat()), n + 1, "what comes after its place opened is no step of the boot");
        assert_eq!(steps("no tag\n\n"), 0);

        let gates = Path::new(r"C:\Users\me\.gate\studio-win");
        let gone = "x [FLog::Error] Asset folder path C:/Users/Me/.gate/studio-win/version-a/content doesn't exist\n";
        assert!(files_missing(&[START, gone].concat(), gates));
        assert!(!files_missing(START, gates));
        assert!(!files_missing(&gone.replace("/.gate/studio-win", "/AppData/Local/Roblox/Versions"), gates));
    }

    #[test]
    fn sign_in_codes_and_keys_never_leave_the_module() {
        let dir = scratch("scrub");
        let file = dir.join("gate-a.rbxl");
        let since = SystemTime::now();
        let more = "ran on into not-a-real-key-2\n\
            \"privateKey\": \"-----BEGIN\n\
            not-a-real-key-3\n\
            2026-12-14T03:00:04.900Z,4.9,c3b8,6,Info [FLog::Http] body={\\\"code\\\":\\\"MADEUP4\\\"}\n\
            2026-12-14T03:00:04.950Z,4.9,c3b8,6,Info [FLog::Http] authToken=MADEUP5\n\
            2026-12-14T03:00:05.000Z,5.0,c3b8,6,Info [FLog::LoginController] external login code MADEUP2\n\
            2026-12-14T03:00:05.100Z,5.1,c3b8,6,Info [FLog::Http] GET /x?ticket=%2FMADEUP3\n\
            2026-12-14T03:00:06.000Z,6.0,c3b8,6,Info [FLog::Http] statusCode=4010, exit code=5, kept\n";
        std::fs::write(dir.join("1_Studio_a_last.log"), [&head(&file), START, PAGE, more].concat()).unwrap();
        let (_, lines) = tail(&dir, &file, since, 15).unwrap();
        let all = lines.join("\n");
        assert!(!all.contains("MADEUP") && !all.contains("not-a-real-key") && !all.contains("QuickSignIn"), "{all}");
        assert!(all.contains("category 'Local'") && lines.last().unwrap().ends_with("kept"), "{all}");

        // the part read starts inside a line to scrub: what is left of it says nothing of it
        let long = format!("2026-12-14T03:00:04.100Z,4.1,c5e0,6,Info [FLog::QuickSignInUtil] body={}MADEUPEND\nnot-a-real-key-4\n", "z".repeat(70 * 1024));
        std::fs::write(dir.join("1_Studio_a_last.log"), [&head(&file), START, &long, YES].concat()).unwrap();
        let (_, lines) = tail(&dir, &file, since, 15).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(lines, [YES.trim_end()]);
    }

    /// Two Studios booting at once, and the person's: each copy gets its own log, whichever is newest.
    #[test]
    fn a_studios_own_log_is_found_by_its_command_line() {
        let dir = scratch("own");
        let (a, b, aa) = (dir.join("copies").join("gate-a.rbxl"), dir.join("copies").join("gate-b.rbxl"), dir.join("copies").join("gate-aa.rbxl"));
        let log = |n: &str, text: String| {
            let p = dir.join(format!("{n}_last.log"));
            std::fs::write(&p, text).unwrap();
            std::thread::sleep(Duration::from_millis(150)); // more than GRAIN
            p
        };
        let first = SystemTime::now();
        let old = log("1_Studio_a", head(&a) + PAGE);
        let second = SystemTime::now();
        assert_eq!(own(&dir, &a, second), None, "an earlier start's log isn't this one's");
        let la = log("2_Studio_a", head(&a) + START);
        let lb = log("3_Studio_b", head(&b) + PAGE);
        log("4_Studio_aa", head(&aa) + PAGE);
        log("5_Studio_person", "Command line:\nC:\\x\\RobloxStudioBeta.exe\n\n".to_string() + PAGE);
        log("6_Player_x", head(&a) + PAGE);
        assert_eq!(own(&dir, &a, second), Some(la.clone()));
        assert_eq!(own(&dir, &a, first), Some(la.clone()), "the newest of its starts");
        assert_eq!(own(&dir, &b, second), Some(lb));
        assert_ne!(old, la);
        // no tail from another Studio's log
        assert_eq!(tail(&dir, &dir.join("gate-c.rbxl"), first, 5), None);
        // Studio's slashes and case don't matter
        let slashed = format!("Command line:\n\"X.exe\" \"{}\"\n", a.display().to_string().replace('\\', "/").to_uppercase());
        assert_eq!(whose(&slashed, &a), Whose::Own);
        assert_eq!(whose("Command line", &a), Whose::Untold);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_later_sign_in_is_seen_in_any_studios_log() {
        let dir = scratch("later");
        let at = |iso: &str| UNIX_EPOCH + Duration::from_secs(crate::auth::parse_iso(iso).unwrap());
        let mut w = Watch::default();
        let person = dir.join("1_Studio_person_last.log");
        // the person's Studio, left at its sign-in page
        std::fs::write(&person, [START, PAGE].concat()).unwrap();
        let since = at("2026-12-14T03:00:05Z");
        assert!(!w.signed_in_since(&dir, since));
        // they sign in there
        std::fs::write(&person, [START, PAGE, DONE].concat()).unwrap();
        assert!(w.signed_in_since(&dir, since));
        assert!(!w.signed_in_since(&dir, since), "nothing new was written");
        // an older sign-in is none, however new the log's last line; nor is one a page followed
        let mut w = Watch::default();
        assert!(!w.signed_in_since(&dir, at("2026-12-14T03:00:10Z")));
        std::fs::write(&person, [START, DONE, PAGE].concat()).unwrap();
        assert!(!Watch::default().signed_in_since(&dir, at("2026-12-14T03:00:00Z")));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(line_ms(DONE.trim()), Some(crate::auth::parse_iso("2026-12-14T03:00:09Z").unwrap() * 1000 + 500));
    }
}

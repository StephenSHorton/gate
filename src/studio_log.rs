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
//! The login itself runs from `login (automatic) [start]` to `login [end][success]` or `[failure]`
//! (1,686 of them: half under 0.4 s, the slowest 10 s). Often Studio renews its refresh token then
//! (8% of those, 32 of the 52 starts of 12-24), which uses the old one up, so a Studio killed in
//! between can sign the person out of every Studio ([`signing_in`], [`busy`]). A multiplayer test's
//! server and clients log in too, each in a log of its own that names the copy's file.
//!
//! Two that renew at once sign the person out as well: both read the same token, Roblox refuses the
//! second, and that one deletes the sign-in they share. So Studios start one after the other
//! ([`starting`]). It happened twice on 12-24, each time to two Studios started in the same second:
//! both logs say `Retrieved new access token` within 0.05 s, one login ends in `[failure]` and a
//! logout, and the next start meets the sign-in page. Two more pairs of one second that didn't
//! renew were fine, and so was every start 10 s or more after another's renewal. Those 52 logs have
//! every login within 5 s of the process's start, but for one of a person at the sign-in page, and
//! no renewal later, though one Studio ran for 28 hours.
//!
//! **A line's time of day runs ahead** by as long as Studio took to its first line (18 s on a full
//! CPU); its second field is the process's age in seconds, and right.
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

/// A login begins (`[FLog::StudioKeyEvents] login (automatic) [start]`) and ends.
const LOGIN_START: (&str, &str) = ("login (", "[start]");
const LOGIN_END: &str = "login [end]";

/// Where the login begins that is under way at the end of `log`: begun, not ended, and no sign-in
/// page shown since.
fn under_way(log: &str) -> Option<usize> {
    let line = |at: usize| log[at..].lines().next().unwrap_or_default();
    let start = log.rmatch_indices(LOGIN_START.0).map(|(at, _)| at).find(|at| line(*at).contains(LOGIN_START.1))?;
    let since = &log[start..];
    (!since.contains(LOGIN_END) && !SIGNED_OUT.iter().any(|m| since.contains(m))).then_some(start)
}

/// Whether a sign-in is under way at the end of `log`. Pure.
pub fn signing_in(log: &str) -> bool {
    under_way(log).is_some()
}

/// Whether the Studio that wrote `log`, `age` after its process started, must not be stopped yet:
/// it is [`signing_in`], or its login went through less than `settle` ago, so the new token may not
/// be saved. Pure.
pub fn busy(log: &str, age: Duration, settle: Duration) -> bool {
    if signing_in(log) {
        return true;
    }
    // (a NO after it, that Studio starting over, changes nothing about the token)
    if sign_in_of(log) == SignIn::SignedOut {
        return false;
    }
    let Some(end) = log.rfind(LOGIN_DONE).and_then(|at| age_at(log, at)) else { return false };
    // the age, or what it wrote since
    let last = log.lines().rev().find_map(line_age).unwrap_or(end);
    age.max(last).saturating_sub(end) < settle
}

/// A login that takes this long hangs (the slowest of 1,686 took 10 s) and holds up nobody else.
const HANGS: Duration = Duration::from_secs(15);

/// Whether the Studio that wrote `log` (None: none known), `age` after its process started, may still
/// renew its sign-in, so that no other may start: until its log says how its login went or shows the
/// sign-in page, `limit` at most, and `settle` after a login that went through. One under way at
/// `limit`, begun late on a full CPU, holds on until it ends or [`HANGS`]. Pure.
pub fn starting(log: Option<&str>, age: Duration, limit: Duration, settle: Duration) -> bool {
    let Some(log) = log else { return age < limit };
    if let Some(at) = under_way(log) {
        return age < limit || age_at(log, at).is_some_and(|began| age < began + HANGS);
    }
    let told = log.contains(LOGIN_END) || matches!(sign_in_of(log), SignIn::Yes | SignIn::SignedOut);
    busy(log, age, settle) || (age < limit && !told)
}

/// How old its process was when Studio wrote the line of `log` that holds the byte `at`.
fn age_at(log: &str, at: usize) -> Option<Duration> {
    let begin = log[..at].rfind('\n').map_or(0, |n| n + 1);
    log[begin..].lines().next().and_then(line_age)
}

/// How old its process was when Studio wrote `line` (its second field). None: no line of a log.
fn line_age(line: &str) -> Option<Duration> {
    line_ms(line)?;
    Duration::try_from_secs_f64(line.split(',').nth(1)?.trim().parse().ok()?).ok()
}

/// The process that wrote `log` (`Constructing UIThreadNotifier for process '<pid>'`, written
/// before any login). Pure.
pub fn pid_of(log: &str) -> Option<u32> {
    log.split_once("UIThreadNotifier for process '")?.1.split('\'').next()?.parse().ok()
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
    named(dir, file, started).next()
}

/// The logs made since `started` whose command line names the place `file`, newest first: its
/// Studio's, and those of the servers and clients of a multiplayer test in it.
pub fn named(dir: &Path, file: &Path, started: SystemTime) -> impl Iterator<Item = PathBuf> {
    let file = file.to_path_buf();
    made_since(dir, started).into_iter().map(|f| f.path).filter(move |p| text(p, 0, HEAD).is_some_and(|t| whose(&t, &file) == Whose::Own))
}

/// The logs of these processes (each with when it started), whatever they were started on: of
/// those that have one yet that says which process writes it ([`pid_of`]).
pub fn of_processes(dir: &Path, which: &[(u32, SystemTime)]) -> Vec<(u32, PathBuf)> {
    let Some(first) = which.iter().map(|(_, started)| *started).min() else { return vec![] };
    let logs: Vec<(u32, Found)> = made_since(dir, first).into_iter().filter_map(|f| Some((pid_of(&text(&f.path, 0, HEAD)?)?, f))).collect();
    // (one made before the process started is an earlier process's of the same number)
    let own = |(pid, started): &(u32, SystemTime)| logs.iter().find(|(p, f)| p == pid && f.made >= grain_before(*started)).map(|(_, f)| (*pid, f.path.clone()));
    which.iter().filter_map(own).collect()
}

fn grain_before(started: SystemTime) -> SystemTime {
    started.checked_sub(GRAIN).unwrap_or(started)
}

/// The logs made since `started`, newest first.
fn made_since(dir: &Path, started: SystemTime) -> Vec<Found> {
    let since = grain_before(started);
    let mut all: Vec<Found> = logs_in(dir).into_iter().filter(|f| f.made >= since).collect();
    all.sort_by_key(|f| std::cmp::Reverse(f.made));
    all
}

/// Read at most this much of a log: the sign-in lines come in its first few seconds.
const READ_MAX: u64 = 32 * 1024 * 1024;

/// A whole log's text.
pub fn read(path: &Path) -> Option<String> {
    text(path, 0, READ_MAX)
}

/// The start of a log, for [`busy`], [`starting`] and [`pid_of`]: a login begins within the first
/// 30 KB (1,766 logs) and ends within 44 KB. Short enough to read while others wait.
pub fn read_start(path: &Path) -> Option<String> {
    text(path, 0, 256 * 1024)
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

    const LOGIN: &str = "2026-12-14T03:00:03.000Z,3.0,c218,6,Info [FLog::StudioKeyEvents] login (automatic) [start]\n";
    const FAILED: &str = "2026-12-14T03:00:04.000Z,4.0,c218,6,Error [FLog::StudioKeyEvents] login [end][failure]\n";

    #[test]
    fn a_sign_in_is_under_way_from_its_start_to_its_end_or_the_sign_in_page() {
        let of = |parts: &[&str]| signing_in(&parts.concat());
        assert!(!of(&[""]) && !of(&[START]) && !of(&[START, DONE]));
        assert!(of(&[START, LOGIN]));
        // as the one killed on 12-14 ended
        assert!(of(&[START, LOGIN, "2026-12-14T03:00:03.400Z,3.4,ad88,6 [FLog::AuthTokenManager] Parsing user id from id token\n"]));
        assert!(!of(&[START, LOGIN, DONE]) && !of(&[START, LOGIN, FAILED]));
        assert!(!of(&[START, LOGIN, PAGE]) && !of(&[START, LOGIN, "x falling back to className: RBX::Studio::LoginDialog\n"]));
        // a later one counts
        assert!(of(&[START, LOGIN, FAILED, PAGE, LOGIN]));
        assert!(!of(&[START, "x login (automatic) [sta"]));
    }

    const NO: &str = "2026-12-14T03:00:09.600Z,9.6,c218,6 [FLog::StudioTimingLog] Authenticated : NO\n";

    #[test]
    fn a_login_just_through_gets_a_moment_to_be_saved() {
        let s = Duration::from_secs_f64;
        let of = |parts: &[&str], age: f64| busy(&parts.concat(), s(age), s(2.0));
        assert!(of(&[START, LOGIN], 500.0), "under way, however old");
        // DONE is at 9.5 s
        assert!(of(&[START, LOGIN, DONE], 9.6) && of(&[START, LOGIN, DONE], 11.4));
        assert!(!of(&[START, LOGIN, DONE], 11.6));
        // its own later lines tell too (YES is at 12 s)
        assert!(!of(&[START, LOGIN, DONE, YES], 9.6));
        // nothing was saved
        assert!(!of(&[START, LOGIN, FAILED], 4.1) && !of(&[START, LOGIN, PAGE], 4.3) && !of(&[START], 2.1));
        // that Studio starts over: its token is as new
        assert!(of(&[START, LOGIN, DONE, NO], 11.4) && !of(&[START, LOGIN, DONE, NO], 11.6));
        // a line with no age
        assert!(!of(&["login [end][success]\n"], 1.0));
    }

    /// Two Studios of the same second, both renewing: the second is told that the token is used up.
    #[test]
    fn the_next_studio_may_start_once_the_last_ones_login_is_over() {
        let s = Duration::from_secs_f64;
        let of = |parts: &[&str], age: f64| starting(Some(&parts.concat()), s(age), s(30.0), s(5.0));
        // no log yet, or none that says anything of its login: the limit
        assert!(starting(None, s(0.0), s(30.0), s(5.0)) && starting(None, s(29.9), s(30.0), s(5.0)));
        assert!(!starting(None, s(30.0), s(30.0), s(5.0)));
        assert!(of(&[""], 0.5) && of(&[START], 2.5) && of(&[START], 29.9) && !of(&[START], 30.0));
        // logging in
        assert!(of(&[START, LOGIN], 3.1) && of(&[START, LOGIN], 29.9) && !of(&[START, LOGIN], 30.0));
        // and still at it past the limit (a full CPU), until that ends or hangs
        const LATE: &str = "2026-12-14T03:00:28.000Z,28.0,c218,6,Info [FLog::StudioKeyEvents] login (automatic) [start]\n";
        const LATE_DONE: &str = "2026-12-14T03:00:38.000Z,38.0,c218,6,Info [FLog::StudioKeyEvents] login [end][success]\n";
        assert!(of(&[START, LATE], 30.0) && of(&[START, LATE], 42.9) && !of(&[START, LATE], 43.0));
        assert!(of(&[START, LATE, LATE_DONE], 38.1) && of(&[START, LATE, LATE_DONE], 42.9) && !of(&[START, LATE, LATE_DONE], 43.1));
        // through at 9.5 s, and 5 s for its token to be saved
        assert!(of(&[START, LOGIN, DONE], 9.6) && of(&[START, LOGIN, DONE, YES], 14.4) && of(&[START, LOGIN, DONE, NO], 14.4));
        assert!(!of(&[START, LOGIN, DONE], 14.6) && !of(&[START, LOGIN, DONE, YES], 14.6) && !of(&[START, LOGIN, DONE, NO], 14.6));
        // nothing was saved: a login that failed, the sign-in page, the older dialog
        assert!(!of(&[START, LOGIN, FAILED], 4.1) && !of(&[START, LOGIN, PAGE], 4.3) && !of(&[START, PAGE], 4.3));
        assert!(!of(&[START, "x falling back to className: RBX::Studio::LoginDialog\n"], 4.0));
        // the person signs in at that page
        assert!(of(&[START, PAGE, LOGIN], 8.0) && of(&[START, PAGE, LOGIN, DONE], 10.0) && !of(&[START, PAGE, LOGIN, DONE], 15.0));
        // a Studio that only says its place opened
        assert!(!of(&[START, YES], 12.1));
    }

    const NAMES_4711: &str = "2026-12-14T03:00:00.800Z,0.8,x,6 [FLog::UIThreadNotifier] Constructing UIThreadNotifier for process '4711' with id 'x'\n";

    #[test]
    fn a_log_names_its_process() {
        assert_eq!(pid_of(&["x\n", NAMES_4711].concat()), Some(4711));
        assert_eq!(pid_of(START), None);
    }

    /// Whatever it was started on, and never an earlier process's log that had the same number.
    #[test]
    fn a_processs_log_is_found_by_its_number_and_start() {
        let dir = scratch("process");
        let log = |n: &str, text: &str| {
            let p = dir.join(format!("{n}_last.log"));
            std::fs::write(&p, text).unwrap();
            std::thread::sleep(Duration::from_millis(150)); // more than GRAIN
            p
        };
        let first = SystemTime::now();
        let old = log("1_Studio_a", NAMES_4711);
        let second = SystemTime::now();
        assert_eq!(of_processes(&dir, &[(4711, second)]), [], "an earlier process's log");
        let new = log("2_Studio_a", &[NAMES_4711, START].concat());
        let other = log("3_Studio_b", &NAMES_4711.replace("4711", "12"));
        log("4_Studio_untold", START);
        log("5_Player_x", NAMES_4711);
        assert_eq!(of_processes(&dir, &[(4711, second), (12, second), (13, second)]), [(4711, new.clone()), (12, other)]);
        assert_eq!(of_processes(&dir, &[(4711, first)]), [(4711, new.clone())], "the newest");
        assert_eq!(of_processes(&dir, &[]), []);
        assert_ne!(old, new);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reads this PC's real logs (`GATE_STUDIO_LOGS` or Studio's folder) and prints counts and the
    /// ids of the logs that end inside a sign-in, never a line of one.
    #[test]
    #[ignore = "reads the real Studio logs of this computer"]
    fn how_the_real_logs_end() {
        let dir = crate::studios::studio_logs_dir().unwrap();
        let t = std::time::Instant::now();
        let all = logs_in(&dir);
        println!("{} logs listed in {:?}", all.len(), t.elapsed());
        let (mut signing, mut late_pid, mut no_pid, mut differs) = (vec![], 0, 0, 0);
        for f in &all {
            let Some(whole) = read(&f.path) else { continue };
            if signing_in(&whole) {
                let name = f.path.file_stem().unwrap().to_string_lossy().into_owned();
                signing.push(name.trim_end_matches("_last").rsplit('_').next().unwrap_or("?").to_string());
            }
            differs += usize::from(signing_in(&whole) != signing_in(&read_start(&f.path).unwrap_or_default()));
            if let Some(at) = whole.find("login (automatic) [start]") {
                match whole.find("UIThreadNotifier for process '") {
                    None => no_pid += 1,
                    Some(p) if p > at => late_pid += 1,
                    _ => {}
                }
            }
        }
        println!("{} end signing in: {signing:?}", signing.len());
        println!("read_start says otherwise: {differs}; login before the process is named: {late_pid}; process never named: {no_pid}");
    }

    /// Follows [`starting`] through this PC's real logs, a tenth of a second at a time, and prints when
    /// each start would have let the next one go, whether a login began after that, and whether the
    /// logs of the Studios that run now are found. Counts and seconds only, never a line of a log.
    /// Starts nothing.
    #[cfg(windows)]
    #[test]
    #[ignore = "reads the real Studio logs of this computer"]
    fn when_the_real_starts_let_the_next_one_go() {
        let dir = crate::studios::studio_logs_dir().unwrap();
        let turns = crate::studios::StartTurns::default();
        let (mut free, mut late, mut others) = (vec![], 0, 0);
        for f in logs_in(&dir) {
            let Some(whole) = read_start(&f.path) else { continue };
            if pid_of(&text(&f.path, 0, HEAD).unwrap_or_default()).is_none() {
                others += 1; // the installer's
                continue;
            }
            // where each line ends, and how old its process was then
            let mut lines: Vec<(Duration, usize, bool)> = vec![];
            let mut end = 0;
            for line in whole.split_inclusive('\n') {
                end += line.len();
                lines.push((line_age(line).or(lines.last().map(|(age, ..)| *age)).unwrap_or_default(), end, line.contains(LOGIN_START.0) && line.contains(LOGIN_START.1)));
            }
            let so_far = |age: Duration| lines.iter().take_while(|(a, ..)| *a <= age).last().map_or("", |(_, end, _)| &whole[..*end]);
            let gone = (0..600).map(|n| Duration::from_millis(n * 100)).find(|age| !starting(Some(so_far(*age)), *age, turns.limit, turns.settle)).unwrap();
            late += lines.iter().filter(|(age, _, login)| *login && *age > gone).count();
            free.push(gone.as_secs_f64());
        }
        free.sort_by(f64::total_cmp);
        let at = |f: f64| free[((f * free.len() as f64) as usize).min(free.len() - 1)];
        println!("{} starts ({others} other logs) let the next one go: half by {} s, 90% by {} s, the last at {} s", free.len(), at(0.5), at(0.9), at(1.0));
        println!("{late} logins began after that");
        let running: Vec<(u32, SystemTime)> =
            crate::runner::pids_named(crate::runner::STUDIO_PROCESS).unwrap().into_iter().filter_map(|p| Some((p, crate::runner::process_created(p).ok()?))).collect();
        let t = std::time::Instant::now();
        println!("{} Studios run, the logs of {} found in {:?}", running.len(), of_processes(&dir, &running).len(), t.elapsed());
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

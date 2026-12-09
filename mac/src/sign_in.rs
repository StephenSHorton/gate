//! Keeping the person signed in to Studio (design section 22). Studio's refresh token is used up
//! each time Studio renews its sign-in, and macOS writes the new one to disk 2 to 3 s after Studio
//! saves it: a Studio killed sooner loses it, and the person is signed out of every Studio. So
//! before a kill gate chooses, a Studio gets time: [`SAVED_US`] since it last saved a token, going
//! by its own log, and [`YOUNG_US`] since it started, for one it may be about to save. Never more
//! than [`CAP_US`] in all.
//!
//! Two Studios that start together can both renew with the same token: Roblox refuses the second,
//! which then deletes the sign-in they share. Studio renews only as it starts, so gate starts one
//! at a time ([`starting`]).

/// How long macOS gets to write a token Studio saved.
pub const SAVED_US: u64 = 5_000_000;
/// How old a Studio must be. Enough by itself when its log can't be found.
pub const YOUNG_US: u64 = 10_000_000;
/// The longest a kill waits: enough for a token saved just before a Studio is [`YOUNG_US`] old.
pub const CAP_US: u64 = YOUNG_US + SAVED_US;

/// How much longer a kill must wait (microseconds; 0: kill). Times are since 1970:
/// `created`, when the Studio started; `saved`, when its log says it last saved a token (`None` if
/// it didn't, or has no log gate can read). `waited` is how long the kill has waited, by a clock
/// nobody can set, so the cap holds whatever the Mac's clock does.
pub fn left(now: u64, created: u64, saved: Option<u64>, waited: u64) -> u64 {
    let rest = |since: u64, need: u64| need.saturating_sub(now.saturating_sub(since));
    let want = rest(created, YOUNG_US).max(saved.map_or(0, |s| rest(s, SAVED_US)));
    want.min(CAP_US.saturating_sub(waited))
}

/// When a Studio's log (or the end of it) says it last saved a refresh token.
pub fn last_saved(log: &str) -> Option<u64> {
    log.lines().rev().find(|l| l.contains("Saving ") && l.contains("oauth2RefreshToken")).and_then(|l| time_of(l.split(',').next()?))
}

/// How long a start can keep the next one waiting, if its log never says how its sign-in went.
pub const START_US: u64 = 30_000_000;

/// Whether a Studio may still be renewing its sign-in, so that no other may start: until its log
/// says it signed in or shows the login dialog, at most [`START_US`], and [`SAVED_US`] after any
/// token it saved, so that the next one reads that. A time in the future (the clock was set back)
/// holds nothing up.
pub fn starting(now: u64, created: u64, log: Option<&str>) -> bool {
    let within = |since: u64, limit: u64| now.checked_sub(since).is_some_and(|age| age < limit);
    let done = log.is_some_and(|l| l.contains("Authenticated : YES") || signed_out(l));
    (!done && within(created, START_US)) || log.and_then(last_saved).is_some_and(|s| within(s, SAVED_US))
}

/// Whether a Studio's log shows its login dialog.
pub fn signed_out(log: &str) -> bool {
    log.contains("RBX::Studio::LoginDialog")
}

/// Whether a Studio's log shows its box about a plugin that doesn't respond, still open: Studio waits
/// on it, and it can't be hidden. gate's own plugin runs `gate test`'s specs, so a slow one brings it up.
pub fn hung(log: &str) -> bool {
    let open = log.lines().rev().find(|l| (l.contains("Showing native message box") && l.contains("is not responding")) || (l.contains("PluginHangMonitorLog") && l.contains("Native dialog closed")));
    open.is_some_and(|l| l.contains("is not responding"))
}

/// `2026-12-08T20:03:38.019Z` in microseconds since 1970.
fn time_of(s: &str) -> Option<u64> {
    let s = s.trim().strip_suffix('Z')?;
    let (day, clock) = s.split_once('T')?;
    let nums = |s: &str, by: char| -> Option<Vec<u64>> { s.split(by).map(|p| p.parse().ok()).collect() };
    let (clock, frac) = clock.split_once('.').unwrap_or((clock, "0"));
    let (&[y, m, d], &[h, min, sec]) = (&nums(day, '-')?[..], &nums(clock, ':')?[..]) else { return None };
    if !(1970..10_000).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || min > 59 || sec > 60 {
        return None;
    }
    let frac: String = frac.chars().chain("000000".chars()).take(6).collect();
    // Days since 1970, with March as the first month of the year.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468;
    Some((((days * 24 + h) * 60 + min) * 60 + sec) * 1_000_000 + frac.parse::<u64>().ok()?)
}

#[cfg(target_os = "macos")]
pub use real::{at_box, at_login, left_now, matters, starting_now, wait};

#[cfg(target_os = "macos")]
mod real {
    use crate::record::{Id, Verdict};
    use crate::{route, sys};
    use std::io::{Read, Seek, SeekFrom};
    use std::path::Path;
    use std::time::Duration;

    /// Tests only: a program that isn't an app waits too.
    const TEST_ENV: &str = "GATE_HOLD_SIGN_IN";

    /// Whether a program is a Studio that signs in (the fake doesn't).
    pub fn matters(exe: &Path) -> bool {
        route::app_of(exe).is_some() || std::env::var_os(TEST_ENV).is_some()
    }

    /// [`super::left`] for a running Studio, by the log that process itself has open. `asked`: when the
    /// kill was first wanted ([`sys::awake_ms`]).
    pub fn left_now(studio: Id, asked: u64) -> u64 {
        let saved = log_of(studio.pid).and_then(|t| super::last_saved(&t));
        super::left(sys::now_us(), studio.created, saved, sys::awake_ms().saturating_sub(asked) * 1000)
    }

    /// The end of the log a process has open.
    fn log_of(pid: u32) -> Option<String> {
        sys::open_files(pid).iter().find(|p| is_log(p)).and_then(|p| tail(p))
    }

    /// Tests only: the fakes whose arguments name this folder take turns too.
    const TEST_TURNS: &str = "GATE_START_TURNS";

    /// A Studio of program name `name` (gate's, the person's or another gate's) that may still be
    /// renewing its sign-in, if starting `exe` must wait for it ([`super::starting`]).
    pub fn starting_now(exe: &Path, name: &str) -> Option<u32> {
        let only = std::env::var(TEST_TURNS).ok();
        if route::app_of(exe).is_none() && only.is_none() {
            return None;
        }
        let studios = sys::list_named(name).unwrap_or_default().into_iter();
        studios.filter(|(_, args)| only.as_ref().is_none_or(|dir| args.join(" ").contains(dir))).map(|(pid, _)| pid).find(|pid| {
            sys::id_of(*pid).is_some_and(|id| super::starting(sys::now_us(), id.created, log_of(*pid).as_deref()))
        })
    }

    /// Whether a Studio shows its login dialog.
    pub fn at_login(pid: u32) -> bool {
        log_of(pid).is_some_and(|l| super::signed_out(&l))
    }

    /// Whether a Studio shows its "not responding" box ([`super::hung`]).
    pub fn at_box(pid: u32) -> bool {
        log_of(pid).is_some_and(|l| super::hung(&l))
    }

    fn is_log(p: &Path) -> bool {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        p.parent().is_some_and(|d| d.ends_with("Logs/Roblox")) && name.contains("_Studio_") && name.ends_with(".log")
    }

    /// Far more than Studio logs in 5 s.
    fn tail(p: &Path) -> Option<String> {
        let mut f = std::fs::File::open(p).ok()?;
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(1 << 20))).ok()?;
        let mut buf = vec![];
        f.take(1 << 21).read_to_end(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf).into_owned())
    }

    /// Waits until a Studio that is proven ours may be killed, for killers other than its holder.
    pub fn wait(studio: Id) {
        if sys::prove(studio) != Verdict::Ours || !sys::program(studio.pid).is_some_and(|p| matters(Path::new(&p))) {
            return;
        }
        let asked = sys::awake_ms();
        loop {
            let left = left_now(studio, asked);
            if left == 0 || sys::prove(studio) != Verdict::Ours {
                return;
            }
            std::thread::sleep(Duration::from_micros(left.min(200_000)));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_process_is_asked_for_its_own_log() {
            let dir = std::env::temp_dir().join(format!("gate-signin-{}", sys::random_hex(6))).join("Logs").join("Roblox");
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.canonicalize().unwrap().join("1_Studio_a_last.log");
            let me = std::process::id();
            assert!(!sys::open_files(me).contains(&path));
            let f = std::fs::File::create(&path).unwrap();
            assert!(sys::open_files(me).contains(&path));
            assert!(is_log(&path) && !is_log(&path.with_file_name("1_Player_a_last.log")));
            drop(f);
            let _ = std::fs::remove_dir_all(dir.parent().unwrap().parent().unwrap());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000;
    const NOW: u64 = 1_000_000 * S;

    #[test]
    fn a_kill_waits_for_a_token_just_saved() {
        let old = NOW - 100 * S;
        assert_eq!(left(NOW, old, Some(NOW - 2 * S), 0), 3 * S);
        assert_eq!(left(NOW, old, Some(NOW - 5 * S), 0), 0);
        assert_eq!(left(NOW, old, None, 0), 0);
    }

    #[test]
    fn a_kill_waits_for_a_young_studio() {
        assert_eq!(left(NOW, NOW - 4 * S, Some(NOW - 3 * S), 0), 6 * S);
        assert_eq!(left(NOW, NOW - 9 * S, Some(NOW - S), 0), 4 * S);
        assert_eq!(left(NOW, NOW - 10 * S, None, 0), 0);
    }

    #[test]
    fn a_token_saved_late_in_a_young_studios_wait_still_gets_its_time() {
        // Asked at age 1 s, saved at age 9 s: killed at age 14 s.
        assert_eq!(left(NOW, NOW - 10 * S, Some(NOW - S), 9 * S), 4 * S);
        assert_eq!(left(NOW, NOW - 13 * S, Some(NOW - 4 * S), 12 * S), S);
        assert_eq!(left(NOW, NOW - 14 * S, Some(NOW - 5 * S), 13 * S), 0);
    }

    #[test]
    fn without_a_log_it_waits_until_ten_seconds_old_and_no_more() {
        assert_eq!(left(NOW, NOW, None, 0), 10 * S);
        assert_eq!(left(NOW, NOW - 3 * S, None, 3 * S), 7 * S);
        assert_eq!(left(NOW, NOW - 11 * S, None, 0), 0);
    }

    #[test]
    fn no_wait_goes_past_the_cap() {
        // Saved again and again, or a clock set back by a quarter of an hour.
        assert_eq!(left(NOW, NOW - 60 * S, Some(NOW), 13 * S), 2 * S);
        assert_eq!(left(NOW, NOW - 60 * S, Some(NOW), CAP_US), 0);
        assert_eq!(left(NOW, NOW + 900 * S, Some(NOW + 900 * S), CAP_US), 0);
        assert!(left(NOW, NOW + 900 * S, None, 0) <= CAP_US);
    }

    #[test]
    fn a_start_waits_until_the_last_ones_sign_in_is_done() {
        let yes = "x [FLog::StudioTimingLog] Authenticated : YES\n";
        let no = "x [FLog::StudioTimingLog] Authenticated : NO\n";
        let dialog = "x falling back to className: RBX::Studio::LoginDialog\n";
        // 1_796_760_218 s is the save below.
        let saved = "2026-12-08T20:03:38.000Z,2.0,x Saving 857 bytes to key https://www.roblox.com/RobloxStudioAuth/oauth2RefreshToken1.\n";
        let at = 1_796_760_218 * S;
        assert!(starting(NOW, NOW - 2 * S, None));
        assert!(starting(NOW, NOW - 29 * S, Some(no)));
        assert!(!starting(NOW, NOW - 30 * S, Some(no)));
        assert!(!starting(NOW, NOW - 30 * S, None));
        assert!(!starting(NOW, NOW - 2 * S, Some(yes)));
        assert!(!starting(NOW, NOW - 2 * S, Some(dialog)));
        // Signed in, but the token isn't on disk yet, however old the Studio (the person signing in).
        assert!(starting(at + 4 * S, at - 2 * S, Some(&format!("{saved}{yes}"))));
        assert!(starting(at + 4 * S, at - 3600 * S, Some(&format!("{yes}{saved}"))));
        assert!(!starting(at + 5 * S, at - 2 * S, Some(&format!("{saved}{yes}"))));
        // The clock was set back.
        assert!(!starting(NOW, NOW + 900 * S, None));
        assert!(!starting(at - S, at - 60 * S, Some(saved)));
    }

    #[test]
    fn the_not_responding_box_is_read_from_the_log() {
        let shown = "t,16.8,x,6,Warning [FLog::NativeDialogManagerLog] Showing native message box with title: user_Gate.lua is not responding, text: Would you like Studio to stop this plugin?\n";
        let closed = "t,20.0,x,6,Info [FLog::PluginHangMonitorLog] Native dialog closed\n";
        assert!(hung(shown) && hung(&format!("{shown}x\n")) && hung(&format!("{shown}{closed}{shown}")));
        assert!(!hung("") && !hung(&format!("{shown}{closed}")));
        assert!(!hung("t [FLog::NativeDialogManagerLog] Showing native message box with title: Save?, text: x\n"));
    }

    #[test]
    fn the_last_save_is_read_from_the_log() {
        let log = "Command line:\n\
            2026-12-08T20:03:30.000Z,1.0,6b887000,6,Debug [FLog::KeyValueStorage] CookieKeyValueStorage: Saving 857 bytes to key https://www.roblox.com/RobloxStudioAuth/oauth2RefreshToken1.\n\
            2026-12-08T20:03:38.019Z,2.0,6b887000,6,Debug [FLog::KeyValueStorage] CookieKeyValueStorage: Saving 857 bytes to key https://www.roblox.com/RobloxStudioAuth/oauth2RefreshToken1.\n\
            2026-12-08T20:03:39.000Z,3.0,6b887000,6,Debug [FLog::KeyValueStorage] CookieKeyValueStorage: Reading from key https://www.roblox.com/RobloxStudioAuth/oauth2RefreshToken1.\n";
        assert_eq!(last_saved(log), Some(1_796_760_218_019_000));
        assert_eq!(last_saved("nothing"), None);
        assert_eq!(time_of("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(time_of("2024-02-29T12:00:00.5Z"), Some(1_709_208_000_500_000));
        for bad in ["", "2026-13-01T00:00:00Z", "2026-12-08", "x-y-zT0:0:0Z"] {
            assert_eq!(time_of(bad), None, "{bad}");
        }
    }
}

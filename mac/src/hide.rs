//! What to do about a Studio's windows (design section 5), as a pure state machine: the holder
//! feeds [`Hide::step`] what each look saw. Times are milliseconds of awake time.
//!
//! **Boot grace.** Studio shows itself again while it loads (spike M1), so while it boots,
//! showing is answered by hiding at every look, and by a kill only if it stays on the screen all
//! through [`BOOT_ON_SCREEN`] (a box Studio waits on can't be hidden). Boot has settled once
//! [`BOOT_MIN`] has passed and nothing showed for [`BOOT_QUIET`]; at [`BOOT_MAX`] it counts as
//! settled whatever it does, or a Studio that never stops showing would never be stopped.

/// The first spike hid a loading Studio for 20 s.
pub const BOOT_MIN: u64 = 20_000;
pub const BOOT_QUIET: u64 = 5_000;
pub const BOOT_MAX: u64 = 60_000;

/// While it boots: on screen this long without a break, in spite of being hidden at every look.
pub const BOOT_ON_SCREEN: u64 = 5_000;
/// A shorter gap than this is no break.
pub const BREAK: u64 = 200;

/// After boot: on screen this long in spite of being hidden means it won't stay hidden.
pub const MAX_ON_SCREEN: u64 = 2_000;
/// After boot: this many shows within the window, the same.
pub const MAX_SHOWS: usize = 3;
pub const SHOWS_WINDOW: u64 = 60_000;
/// Two shows are separate when at least this long was hidden between them. Without it, a window
/// that flickers while it is being hidden would count several times.
pub const SEPARATE: u64 = 1_000;

/// Time between looks: while it boots or just showed, and otherwise.
pub const FAST: u64 = 10;
pub const SLOW: u64 = 500;

/// No look for this long, and the guard thread stops the Studio.
pub const UNWATCHED: u64 = 10_000;

/// What one look saw, over every process of the Studio.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Look {
    /// Owns a window on the screen.
    pub on_screen: bool,
    /// Is the app in front.
    pub frontmost: bool,
    /// Is an app that says it isn't hidden, perhaps on another Space.
    pub unhidden: bool,
}

impl Look {
    pub fn showing(&self) -> bool {
        self.on_screen || self.frontmost
    }

    /// Tests only: the holder of a fake Studio reads its looks from a file (`GATE_FAKE_SCREEN`).
    pub fn from_text(text: &str) -> Look {
        let has = |w| text.split_whitespace().any(|x| x == w);
        Look { on_screen: has("screen"), frontmost: has("front"), unhidden: has("unhidden") }
    }
}

/// A show. Those while it boots come before all others, so the total at the last of them is how
/// many they were.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    /// Shows so far, boot included.
    pub total: u32,
    pub booting: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Step {
    /// Hide it now.
    pub hide: bool,
    /// A new show began.
    pub shown: Option<Shown>,
    /// It won't stay hidden: kill it.
    pub kill: bool,
}

#[derive(Debug, Clone)]
pub struct Hide {
    started: u64,
    booting: bool,
    /// The last look that didn't find it hidden.
    last_unhidden: Option<u64>,
    /// The show going on: when it began, and the last look that saw it.
    show: Option<(u64, u64)>,
    /// On screen without a break: since when, and the last look that saw it.
    unbroken: Option<(u64, u64)>,
    /// When each show since boot began.
    shows: Vec<u64>,
    total: u32,
}

impl Hide {
    pub fn new(now: u64) -> Hide {
        Hide { started: now, booting: true, last_unhidden: None, show: None, unbroken: None, shows: Vec::new(), total: 0 }
    }

    pub fn booting(&self) -> bool {
        self.booting
    }

    pub fn step(&mut self, now: u64, look: Look) -> Step {
        let mut out = Step { hide: look.showing() || look.unhidden, ..Step::default() };
        if out.hide {
            self.last_unhidden = Some(now);
        }
        if self.booting {
            let age = now.saturating_sub(self.started);
            let quiet = now.saturating_sub(self.last_unhidden.unwrap_or(self.started));
            if age >= BOOT_MAX || (age >= BOOT_MIN && quiet >= BOOT_QUIET) {
                self.booting = false;
                self.show = None; // what showed during boot isn't held against it
            }
        }
        if !look.showing() {
            if self.show.is_some_and(|(_, last)| now.saturating_sub(last) >= SEPARATE) {
                self.show = None;
            }
            return out;
        }
        let since = self.unbroken.filter(|(_, last)| now.saturating_sub(*last) < BREAK).map_or(now, |(since, _)| since);
        self.unbroken = Some((since, now));
        let began = match &mut self.show {
            Some((began, last)) => {
                *last = now;
                *began
            }
            None => {
                self.show = Some((now, now));
                self.total += 1;
                out.shown = Some(Shown { total: self.total, booting: self.booting });
                if !self.booting {
                    self.shows.push(now);
                }
                now
            }
        };
        self.shows.retain(|t| now.saturating_sub(*t) < SHOWS_WINDOW);
        out.kill = if self.booting {
            now.saturating_sub(since) >= BOOT_ON_SCREEN
        } else {
            now.saturating_sub(began) >= MAX_ON_SCREEN || self.shows.len() >= MAX_SHOWS
        };
        out
    }

    /// How long until the next look.
    pub fn pace(&self, now: u64) -> u64 {
        let recent = self.last_unhidden.is_some_and(|t| now.saturating_sub(t) < MAX_ON_SCREEN);
        if self.booting || recent {
            FAST
        } else {
            SLOW
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HIDDEN: Look = Look { on_screen: false, frontmost: false, unhidden: false };
    const ON: Look = Look { on_screen: true, frontmost: false, unhidden: true };
    const FRONT: Look = Look { on_screen: false, frontmost: true, unhidden: true };
    const OFF_SCREEN: Look = Look { on_screen: false, frontmost: false, unhidden: true };

    /// One that booted without showing; returns it and the time.
    fn settled() -> (Hide, u64) {
        let mut h = Hide::new(0);
        assert_eq!(h.step(BOOT_MIN, HIDDEN), Step::default());
        assert!(!h.booting());
        (h, BOOT_MIN)
    }

    #[test]
    fn a_shown_studio_is_hidden_at_once() {
        for look in [ON, FRONT] {
            let (mut h, t) = settled();
            let s = h.step(t + 500, look);
            assert_eq!(s, Step { hide: true, shown: Some(Shown { total: 1, booting: false }), kill: false });
            // Again at every look, but that is still the one show.
            assert_eq!(h.step(t + 510, look), Step { hide: true, shown: None, kill: false });
            assert_eq!(h.step(t + 520, HIDDEN), Step::default());
        }
    }

    #[test]
    fn unhidden_off_screen_is_hidden_and_not_counted() {
        let (mut h, t) = settled();
        for i in 0..1000 {
            assert_eq!(h.step(t + i * SLOW, OFF_SCREEN), Step { hide: true, shown: None, kill: false });
        }
    }

    #[test]
    fn one_that_stays_on_screen_is_killed() {
        let (mut h, t) = settled();
        for ms in (0..MAX_ON_SCREEN).step_by(10) {
            assert!(!h.step(t + ms, ON).kill, "after {ms} ms");
        }
        assert!(h.step(t + MAX_ON_SCREEN, ON).kill);
    }

    #[test]
    fn three_shows_in_a_minute_kill_it_and_two_do_not() {
        let show = |h: &mut Hide, t: u64| {
            let s = h.step(t, ON);
            h.step(t + 10, HIDDEN);
            h.step(t + 10 + SEPARATE, HIDDEN);
            s
        };
        let (mut h, t) = settled();
        assert!(!show(&mut h, t).kill);
        assert!(!show(&mut h, t + 20_000).kill);
        // The first is a minute old by now.
        assert!(!show(&mut h, t + 60_000).kill);
        let third = show(&mut h, t + 70_000);
        assert!(third.kill);
        assert_eq!(third.shown.unwrap().total, 4);

        // A flicker while it is being hidden is one show.
        let (mut h, t) = settled();
        for i in 0..20 {
            let look = if i % 2 == 0 { ON } else { HIDDEN };
            assert!(!h.step(t + i * 10, look).kill);
        }
    }

    #[test]
    fn while_booting_showing_on_and_off_is_hidden_and_not_killed() {
        let mut h = Hide::new(0);
        let mut shows = 0;
        // On screen for most of a minute, with gaps that make many separate shows.
        for t in (0..BOOT_MAX).step_by(FAST as usize) {
            let look = if t % 4000 < 3000 { ON } else { HIDDEN };
            let s = h.step(t, look);
            assert_eq!((s.hide, s.kill), (look.showing(), false), "at {t} ms");
            assert_eq!(h.pace(t), FAST);
            if let Some(shown) = s.shown {
                assert!(shown.booting);
                shows += 1;
            }
        }
        assert!(shows > MAX_SHOWS, "boot's shows are reported: {shows}");
        assert!(h.booting());
    }

    #[test]
    fn one_that_stays_on_screen_while_it_boots_is_killed() {
        for start in [0, 7_000] {
            let mut h = Hide::new(0);
            for t in (start..start + BOOT_ON_SCREEN).step_by(10) {
                // A look in the middle of hiding is no break.
                let look = if t % 1000 == 500 { HIDDEN } else { ON };
                assert!(!h.step(t, look).kill, "at {t} ms");
            }
            assert!(h.booting());
            assert!(h.step(start + BOOT_ON_SCREEN, ON).kill);
        }
    }

    #[test]
    fn boot_settles_once_it_has_been_quiet() {
        let mut h = Hide::new(0);
        h.step(BOOT_MIN - 1000, ON);
        for t in [BOOT_MIN, BOOT_MIN + 3990] {
            h.step(t, HIDDEN);
            assert!(h.booting(), "at {t} ms");
        }
        h.step(BOOT_MIN + 4000, HIDDEN);
        assert!(!h.booting());
        assert_eq!(h.pace(BOOT_MIN + 4000), SLOW);
        // Quiet alone isn't enough: Studio may not have opened a window yet.
        let mut h = Hide::new(0);
        h.step(BOOT_MIN - 10, HIDDEN);
        assert!(h.booting());
        // An unhidden one off screen isn't quiet: it may be about to show.
        h.step(BOOT_MIN - 10, OFF_SCREEN);
        h.step(BOOT_MIN, HIDDEN);
        assert!(h.booting());
    }

    #[test]
    fn the_kill_rules_start_fresh_when_boot_ends() {
        // It shows on and off all through boot: the boot ends anyway, and only then do the 2 s start.
        let mut h = Hide::new(0);
        for t in (0..BOOT_MAX).step_by(10) {
            let look = if t % 4000 < BREAK { HIDDEN } else { ON };
            assert!(!h.step(t, look).kill);
        }
        assert_eq!(h.step(BOOT_MAX, ON).shown, Some(Shown { total: 2, booting: false }));
        assert!(!h.step(BOOT_MAX + MAX_ON_SCREEN - 10, ON).kill);
        assert!(h.step(BOOT_MAX + MAX_ON_SCREEN, ON).kill);

        // Shows during boot don't count towards the three.
        let mut h = Hide::new(0);
        for t in [1000, 4000, 8000] {
            h.step(t, ON);
            h.step(t + SEPARATE, HIDDEN);
        }
        h.step(BOOT_MIN, HIDDEN);
        assert!(!h.booting());
        assert!(!h.step(BOOT_MIN + 10, ON).kill);
    }

    #[test]
    fn it_looks_fast_for_a_while_after_showing() {
        let (mut h, t) = settled();
        assert_eq!(h.pace(t), SLOW);
        h.step(t, ON);
        h.step(t + 10, HIDDEN);
        assert_eq!(h.pace(t + 10), FAST);
        assert_eq!(h.pace(t + MAX_ON_SCREEN), SLOW);
    }

    #[test]
    fn a_fake_screen_is_words() {
        assert_eq!(Look::from_text(""), HIDDEN);
        assert_eq!(Look::from_text("screen unhidden\n"), ON);
        assert_eq!(Look::from_text("front unhidden"), FRONT);
    }
}

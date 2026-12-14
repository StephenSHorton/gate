//! Whether a hidden Studio that hasn't connected yet is slow or stuck, judged by what can be seen
//! of it and not by a flat time (design `docs/design/place-copies.md`, "Slow or stuck").
//!
//! The signs that a start still moves ([`Sign`]), looked for at each watchdog pass: its own log says
//! something it hasn't said before (`studio_log::steps`), or the PC's CPU is [`BUSY`], so that a
//! start may crawl without a word. Its own CPU time isn't used: a Studio draws its window whether it
//! gets on or not (a copy that was up had used more than a core on average; not measured on one
//! that hangs). A log that says Studio's files are missing outweighs every sign: that start is stuck.
//!
//! Measured on the PC's 1,617 hidden starts that came through (12-13): half took 9 s, 5% over 33 s,
//! the slowest 140 s (a full CPU); all but 8 said something new at least every 20 s. One that
//! hung (a broken Studio folder, 3 starts) said nothing new from 26 s on.

use std::time::{Duration, Instant};

/// The PC's CPU load in percent from which a start may be slow with nothing to see.
pub const BUSY: f64 = 85.0;

/// Why a start still counts as moving.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sign {
    /// Its log says something new.
    Log,
    /// The PC's CPU is this busy (percent).
    Busy(f64),
}

impl Sign {
    pub fn say(&self) -> String {
        match self {
            Sign::Log => "its log still showed new steps".into(),
            Sign::Busy(p) => format!("the PC's CPU was {p:.0}% busy"),
        }
    }
}

/// How long a start may take.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Nothing is judged before this (`bootTimeoutSecs`).
    pub timeout: Duration,
    /// With no sign for this long after that, it is stuck.
    pub quiet: Duration,
    /// Whatever the signs say, it ends here (`bootMaxSecs`).
    pub max: Duration,
}

impl Limits {
    pub fn new(timeout: Duration, max: Duration) -> Limits {
        Limits { timeout, quiet: (timeout / 2).min(Duration::from_secs(20)), max: max.max(timeout) }
    }
}

/// What serve has seen of one start.
#[derive(Debug, Default)]
pub struct Boot {
    /// Different things its log has said (`studio_log::steps`).
    steps: usize,
    /// The last sign, and when.
    last: Option<(Instant, Sign)>,
    /// Its log says Studio didn't find its own files (`studio_log::files_missing`).
    pub files_missing: bool,
    /// The PC's CPU load at the last look, in percent.
    pub load: Option<f64>,
}

/// What to do with a start now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    /// Within its time.
    Wait,
    /// Past the timeout and still moving: it gets more time.
    Slow(Sign),
    /// Past the timeout with no sign: stuck.
    Stuck,
    /// At the hard limit, though it still moved.
    TooSlow(Sign),
}

impl Boot {
    /// One look: `steps` in its log (0: no log found), the PC's CPU load if known.
    pub fn look(&mut self, steps: usize, load: Option<f64>, now: Instant) {
        self.load = load;
        if let Some(p) = load.filter(|p| *p >= BUSY) {
            self.last = Some((now, Sign::Busy(p)));
        }
        if steps > self.steps {
            self.steps = steps;
            self.last = Some((now, Sign::Log));
        }
    }

    /// Judges a start that began `elapsed` ago. Pure.
    pub fn judge(&self, elapsed: Duration, now: Instant, l: &Limits) -> Verdict {
        if elapsed < l.timeout {
            return Verdict::Wait;
        }
        if self.files_missing {
            return Verdict::Stuck;
        }
        match self.last.filter(|(at, _)| now.saturating_duration_since(*at) < l.quiet) {
            Some((_, s)) if elapsed >= l.max => Verdict::TooSlow(s),
            Some((_, s)) => Verdict::Slow(s),
            None => Verdict::Stuck,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn a_start_that_moves_gets_more_time_up_to_the_hard_limit() {
        let l = Limits::new(S(45), S(180));
        let t0 = Instant::now();
        let mut b = Boot::default();
        // no sign at all: the flat timeout, as before
        assert_eq!(b.judge(S(44), t0 + S(44), &l), Verdict::Wait);
        assert_eq!(b.judge(S(45), t0 + S(45), &l), Verdict::Stuck);
        // its log goes on
        b.look(10, Some(20.0), t0 + S(40));
        assert_eq!(b.judge(S(45), t0 + S(45), &l), Verdict::Slow(Sign::Log));
        // the same lines again are no sign
        b.look(10, Some(20.0), t0 + S(59));
        assert_eq!(b.judge(S(60), t0 + S(60), &l), Verdict::Stuck);
        b.look(11, None, t0 + S(60));
        assert_eq!(b.judge(S(79), t0 + S(79), &l), Verdict::Slow(Sign::Log));
        // a full CPU: quiet is no proof
        b.look(11, Some(99.0), t0 + S(80));
        assert_eq!(b.judge(S(99), t0 + S(99), &l), Verdict::Slow(Sign::Busy(99.0)));
        // the hard limit holds whatever the signs say, and tells slow from stuck
        b.look(12, Some(99.0), t0 + S(179));
        assert_eq!(b.judge(S(180), t0 + S(180), &l), Verdict::TooSlow(Sign::Log));
        assert_eq!(b.judge(S(200), t0 + S(200), &l), Verdict::Stuck);
        // its files are missing: a full CPU doesn't hide that
        b.look(13, Some(99.0), t0 + S(45));
        b.files_missing = true;
        assert_eq!(b.judge(S(44), t0 + S(45), &l), Verdict::Wait);
        assert_eq!(b.judge(S(45), t0 + S(45), &l), Verdict::Stuck);
    }

    #[test]
    fn the_hard_limit_is_never_under_the_timeout() {
        let l = Limits::new(S(600), S(180));
        assert_eq!((l.max, l.quiet), (S(600), S(20)));
    }
}

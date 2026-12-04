//! Serve's event log: what plugins and agents did, for the Gate panel in Studio
//! (`GET /gate/events?since=<seq>`, protocol 7).
//!
//! A bounded ring of `{seq, at, level, text}`. `seq` counts up from 1 for this serve's life;
//! `at` is unix seconds. Its mutex is a leaf: nothing else is locked while it is held, so it can
//! be written under the Gate lock or the Studios lock alike.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Events kept; older ones drop off.
pub const KEEP: usize = 500;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Event {
    pub seq: u64,
    pub at: f64,
    pub level: &'static str,
    pub text: String,
}

#[derive(Default)]
struct Ring {
    /// The seq the next event gets (1 for the first).
    next: u64,
    items: VecDeque<Event>,
}

pub struct Events {
    ring: Mutex<Ring>,
    /// This serve process (its start, unix milliseconds): a caller whose `since` came from an
    /// earlier serve sees it change and asks again from 0.
    serve: u64,
}

impl Default for Events {
    fn default() -> Self {
        let serve = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        Events { ring: Mutex::default(), serve }
    }
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

impl Events {
    fn push(&self, level: &'static str, text: String) {
        let mut r = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        if r.next == 0 {
            r.next = 1;
        }
        let seq = r.next;
        r.next += 1;
        r.items.push_back(Event { seq, at: now(), level, text });
        while r.items.len() > KEEP {
            r.items.pop_front();
        }
    }

    pub fn info(&self, text: impl Into<String>) {
        self.push("info", text.into());
    }

    pub fn warn(&self, text: impl Into<String>) {
        self.push("warn", text.into());
    }

    /// `warn`, unless the newest event already says exactly this (an error a retry loop hits
    /// again and again shows once).
    pub fn warn_once(&self, text: impl Into<String>) {
        let text = text.into();
        {
            let r = self.ring.lock().unwrap_or_else(|e| e.into_inner());
            if r.items.back().is_some_and(|e| e.level == "warn" && e.text == text) {
                return;
            }
        }
        self.push("warn", text);
    }

    /// Events with `seq >= since`, and the seq to ask for next. A `since` beyond what this serve
    /// has handed out (the caller knew an earlier serve) starts over from the oldest kept.
    pub fn since(&self, since: u64) -> (Vec<Event>, u64) {
        let r = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        let next = r.next.max(1);
        let from = if since > next { 0 } else { since };
        (r.items.iter().filter(|e| e.seq >= from).cloned().collect(), next)
    }

    /// `GET /gate/events?since=` answer: `{events, next, serve}`.
    pub fn json_since(&self, since: u64) -> Value {
        let (events, next) = self.since(since);
        json!({"events": events, "next": next, "serve": self.serve})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_and_filtered_by_seq() {
        let ev = Events::default();
        assert_eq!(ev.since(0), (vec![], 1));
        ev.info("a");
        ev.warn("b");
        let (all, next) = ev.since(0);
        assert_eq!(all.iter().map(|e| (e.seq, e.level, e.text.as_str())).collect::<Vec<_>>(), vec![(1, "info", "a"), (2, "warn", "b")]);
        assert_eq!(next, 3);
        // asking from `next` gives nothing new; from 2 only b
        assert!(ev.since(3).0.is_empty());
        assert_eq!(ev.since(2).0.len(), 1);
        for i in 0..KEEP + 20 {
            ev.info(format!("e{i}"));
        }
        let (kept, next) = ev.since(0);
        assert_eq!(kept.len(), KEEP);
        assert_eq!(next, (KEEP + 23) as u64);
        assert_eq!(kept.last().unwrap().seq, next - 1);
        assert_eq!(kept[0].seq, next - KEEP as u64);
    }

    #[test]
    fn a_since_from_an_earlier_serve_starts_over() {
        let ev = Events::default();
        ev.info("x");
        let (got, next) = ev.since(900);
        assert_eq!((got.len(), next), (1, 2));
    }

    #[test]
    fn the_answer_names_this_serve() {
        let ev = Events::default();
        let v = ev.json_since(0);
        assert!(v["serve"].as_u64().is_some_and(|s| s > 0));
        assert_eq!(v["serve"], ev.json_since(5)["serve"]);
    }

    #[test]
    fn warn_once_drops_a_repeat() {
        let ev = Events::default();
        ev.warn_once("git failed");
        ev.warn_once("git failed");
        ev.info("ok");
        ev.warn_once("git failed");
        assert_eq!(ev.since(0).0.len(), 3);
    }
}

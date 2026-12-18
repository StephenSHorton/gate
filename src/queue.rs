//! Serve's line for hidden Studios (design `docs/design/shared-studios.md`, "Built: queue and idle
//! reclaim", part 2): copy starts (`gate studio up --wait`) and one-shot `gate test` Studios that
//! don't fit wait here in arrival order. The types only; the admission rule is
//! `runner::admit_queue`, and the queue lives in `Studios`' `Inner`, under the Studios lock.

use crate::requester::Requester;
use serde_json::{json, Value};
use std::time::{Duration, Instant, SystemTime};

/// What a waiter needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// A copy Studio: a slot under `maxStudios` and RAM.
    Copy,
    /// A `gate test` Studio: RAM only.
    Test,
}

impl Need {
    pub fn as_str(self) -> &'static str {
        match self {
            Need::Copy => "copy",
            Need::Test => "test",
        }
    }
}

/// One waiter (or several for the same copy, `also`).
#[derive(Clone, Debug)]
pub struct Entry {
    /// The copy id, or the test place `test-<n>`: the key.
    pub id: String,
    pub need: Need,
    /// The first requester; later ones for the same copy go in `also`.
    pub by: Option<Requester>,
    pub also: Vec<Option<Requester>>,
    pub since: Instant,
    pub since_at: SystemTime,
    /// Last sign the waiter is still there.
    pub renewed: Instant,
    /// Serve threads waiting on it right now.
    pub attached: u32,
    /// As last judged: `slot`, `memory`, `sign-in`, `serve`, ...
    pub waiting_for: &'static str,
    /// The error text of the last judgement (the numbers), for the 409.
    pub error: String,
    /// Copies stopped for it so far.
    pub reclaims: Vec<String>,
    /// A reclaim round for it is under way: the copy it stops.
    pub reclaiming: Option<String>,
    /// Watchdog passes since it began waiting (reclaim waits for one).
    pub passes: u32,
    pub hear: bool,
    pub force: bool,
}

impl Entry {
    pub fn new(id: &str, need: Need, by: Option<Requester>, hear: bool, force: bool) -> Entry {
        let now = Instant::now();
        Entry {
            id: id.to_string(),
            need,
            by,
            also: vec![],
            since: now,
            since_at: SystemTime::now(),
            renewed: now,
            attached: 0,
            waiting_for: "slot",
            error: String::new(),
            reclaims: vec![],
            reclaiming: None,
            passes: 0,
            hear,
            force,
        }
    }

    /// The requester's label.
    pub fn label(&self) -> String {
        crate::requester::label_of(self.by.as_ref())
    }

    /// Nobody waits on it now and nobody asked again for `keep`: its CLI went away.
    pub fn expired(&self, keep: Duration) -> bool {
        self.attached == 0 && self.renewed.elapsed() >= keep
    }
}

/// The line, in arrival order; keyed by `id`, so no duplicates.
#[derive(Default, Debug)]
pub struct Queue {
    pub entries: Vec<Entry>,
}

impl Queue {
    pub fn position(&self, id: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Adds `e` at the back, or (same id) renews the entry there and notes `e.by` in `also`.
    /// True when it was new.
    pub fn add(&mut self, e: Entry) -> bool {
        if let Some(old) = self.get_mut(&e.id) {
            old.renewed = Instant::now();
            if old.by != e.by && !old.also.contains(&e.by) {
                old.also.push(e.by);
            }
            return false;
        }
        self.entries.push(e);
        true
    }

    pub fn remove(&mut self, id: &str) -> Option<Entry> {
        let i = self.position(id)?;
        Some(self.entries.remove(i))
    }

    /// Takes out the entries nobody waits on that haven't been renewed for `keep`.
    pub fn expire(&mut self, keep: Duration) -> Vec<Entry> {
        let (gone, kept): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut self.entries).into_iter().partition(|e| e.expired(keep));
        self.entries = kept;
        gone
    }

    /// `gate status` / `gate copy list` `queue`.
    pub fn json(&self) -> Value {
        Value::Array(
            self.entries
                .iter()
                .enumerate()
                .map(|(i, e)| {
                    json!({
                        "position": i + 1, "id": e.id, "kind": e.need.as_str(), "waitingFor": e.waiting_for,
                        "since": crate::auth::iso(e.since_at.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)),
                        "waitedSecs": e.since.elapsed().as_secs(),
                        "requester": e.by.as_ref().map(Requester::json).unwrap_or_else(|| json!({"label": crate::requester::OLDER_CLI})),
                        "also": e.also.len(), "reclaims": e.reclaims, "reclaiming": e.reclaiming,
                    })
                })
                .collect(),
        )
    }

    /// The `queue` a waiter's 409 carries: `{position, of, waitingFor, since, ahead}`.
    pub fn place_json(&self, id: &str) -> Value {
        let Some(i) = self.position(id) else { return Value::Null };
        let e = &self.entries[i];
        let ahead: Vec<Value> = self.entries[..i].iter().map(|a| json!({"id": a.id, "kind": a.need.as_str(), "label": a.label(), "waitingFor": a.waiting_for})).collect();
        json!({
            "position": i + 1, "of": self.entries.len(), "waitingFor": e.waiting_for,
            "since": crate::auth::iso(e.since_at.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)),
            "ahead": ahead,
        })
    }

    /// The `queue` a request with no place in line carries: `{ahead}` (everyone).
    pub fn behind_json(&self) -> Value {
        let ahead: Vec<Value> = self.entries.iter().map(|a| json!({"id": a.id, "kind": a.need.as_str(), "label": a.label(), "waitingFor": a.waiting_for})).collect();
        json!({"ahead": ahead, "of": self.entries.len()})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_nobody_renews_expires_and_one_being_waited_on_doesnt() {
        let mut q = Queue::default();
        assert!(q.add(Entry::new("a", Need::Copy, None, false, false)));
        assert!(q.add(Entry::new("b", Need::Test, None, false, false)));
        // a second waiter for the same copy is the same request
        assert!(!q.add(Entry::new("a", Need::Copy, Some(Requester { agent: Some("x".into()), ..Default::default() }), false, false)));
        assert_eq!(q.entries.len(), 2);
        assert_eq!(q.get("a").unwrap().also.len(), 1);
        q.get_mut("a").unwrap().attached = 1;
        std::thread::sleep(Duration::from_millis(30));
        let gone = q.expire(Duration::from_millis(20));
        assert_eq!(gone.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["b"], "b had nobody waiting and wasn't renewed");
        assert_eq!(q.position("a"), Some(0), "a is waited on");
        q.get_mut("a").unwrap().attached = 0;
        q.get_mut("a").unwrap().renewed = Instant::now();
        assert!(q.expire(Duration::from_millis(20)).is_empty(), "renewed just now");
        let v = q.json();
        assert_eq!(v[0]["position"], 1);
        assert_eq!(v[0]["requester"]["label"], crate::requester::OLDER_CLI);
        assert_eq!(q.place_json("a")["of"], 1);
    }
}

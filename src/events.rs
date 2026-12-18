//! Serve's event log: what plugins and agents did, for the Gate panel in Studio
//! (`GET /gate/events?since=<seq>`, protocol 7).
//!
//! A bounded ring of `{seq, at, level, text}`. `seq` counts up from 1 for this serve's life;
//! `at` is unix seconds. Its mutex is a leaf: nothing else is locked while it is held, so it can
//! be written under the Gate lock or the Studios lock alike.

use serde::Serialize;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The studio log's file name in serve's gate home.
pub const STUDIO_LOG: &str = "studio-log.jsonl";

/// The studio log goes to `.1` once it reaches this.
const LOG_ROLL_BYTES: u64 = 16 * 1024 * 1024;

/// How often a throttled fact ([`Events::record`] with `once`) is said again in the ring.
const ONCE_EVERY: Duration = Duration::from_secs(60);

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
    /// `studio-log.jsonl` in serve's gate home, where [`Events::record`] appends a line per fact.
    /// Unset (no file) unless serve's start sets it ([`Events::log_to`]): `Studios::new` and every
    /// in-process test leave it off, so no test writes to the real `~/.gate`.
    log_file: std::sync::OnceLock<PathBuf>,
    /// Held while a line is appended (a leaf, like the ring's), and when each `(kind, id, reason)`
    /// was last said in the ring and on stderr ([`Events::record`]'s `once` throttle).
    log: Mutex<BTreeMap<String, Instant>>,
    /// This serve process (its start, unix milliseconds): a caller whose `since` came from an
    /// earlier serve sees it change and asks again from 0.
    serve: u64,
}

impl Default for Events {
    fn default() -> Self {
        let serve = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        Events { ring: Mutex::default(), serve, log_file: Default::default(), log: Default::default() }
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

    /// Points [`Events::record`]'s JSON lines at `<home>/studio-log.jsonl`. Serve's start only, once.
    pub fn log_to(&self, home: &Path) {
        let _ = self.log_file.set(home.join(STUDIO_LOG));
    }

    /// Tests: the file lines go to `file`.
    pub fn log_to_file(&self, file: PathBuf) {
        let _ = self.log_file.set(file);
    }

    /// Where the studio log is written, if anywhere.
    pub fn log_file(&self) -> Option<&Path> {
        self.log_file.get().map(PathBuf::as_path)
    }

    /// One fact of the queue, reclaim or play guard (design shared-studios.md part 6): a ring
    /// event at `level` with `text`, `gate: <ISO time> <text>` on serve's stderr, and a JSON line
    /// `{at, event, ...fields}` in the studio log (when serve set one). With `once` set to a key
    /// (an id and reason), the ring and stderr say it at most once a minute per key; the file
    /// gets every one.
    pub fn record(&self, level: &'static str, kind: &str, text: impl Into<String>, fields: serde_json::Value, once: Option<String>) {
        let text = text.into();
        let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let iso = iso_ms(at);
        let say = {
            let mut said = self.log.lock().unwrap_or_else(|e| e.into_inner());
            let say = match &once {
                Some(k) => {
                    let key = format!("{kind}\u{1}{k}");
                    let due = said.get(&key).is_none_or(|t| t.elapsed() >= ONCE_EVERY);
                    if due {
                        said.insert(key, Instant::now());
                    }
                    due
                }
                None => true,
            };
            if let Some(f) = self.log_file.get() {
                let mut line = json!({"at": iso, "event": kind, "text": text});
                if let (Some(o), Some(extra)) = (line.as_object_mut(), fields.as_object()) {
                    for (k, v) in extra {
                        o.insert(k.clone(), v.clone());
                    }
                }
                append_line(f, &line.to_string());
            }
            say
        };
        if say {
            eprintln!("gate: {iso} {text}");
            self.push(level, text);
        }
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

/// An ISO time with milliseconds, UTC.
fn iso_ms(d: Duration) -> String {
    let s = crate::auth::iso(d.as_secs());
    match s.strip_suffix('Z') {
        Some(base) => format!("{base}.{:03}Z", d.subsec_millis()),
        None => s,
    }
}

/// Appends `line` to `file`, moving it to `<file>.1` first once it is [`LOG_ROLL_BYTES`] long.
/// Failures are only told on stderr: the log never stops serve.
fn append_line(file: &Path, line: &str) {
    if std::fs::metadata(file).is_ok_and(|m| m.len() >= LOG_ROLL_BYTES) {
        let mut old = file.as_os_str().to_owned();
        old.push(".1");
        let _ = std::fs::rename(file, PathBuf::from(old));
    }
    let r = std::fs::OpenOptions::new().create(true).append(true).open(file).and_then(|mut f| writeln!(f, "{line}"));
    if let Err(e) = r {
        eprintln!("gate: couldn't write {}: {e}", file.display());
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

    #[test]
    fn the_studio_log_is_written_only_where_serve_points_it() {
        // off by default: a fact goes to the ring only
        let ev = Events::default();
        assert!(ev.log_file().is_none());
        ev.record("info", "enqueue", "queued copy a", json!({"id": "a"}), None);
        assert_eq!(ev.since(0).0.len(), 1);
        // pointed at a file: every fact is a line there, the throttled ones once in the ring
        let dir = std::env::temp_dir().join(format!("gate-events-log-{}-{}", std::process::id(), ev.serve));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ev = Events::default();
        ev.log_to(&dir);
        assert_eq!(ev.log_file(), Some(dir.join(STUDIO_LOG).as_path()));
        for _ in 0..3 {
            ev.record("info", "refuse", "refused studio up a: memory", json!({"id": "a", "waitingFor": "memory"}), Some("a memory".into()));
        }
        ev.record("warn", "reclaim", "reclaimed copy b", json!({"id": "b", "victim": "b"}), None);
        let text = std::fs::read_to_string(dir.join(STUDIO_LOG)).unwrap();
        let lines: Vec<serde_json::Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["event"], "refuse");
        assert_eq!(lines[0]["waitingFor"], "memory");
        assert!(lines[3]["at"].as_str().is_some_and(|a| a.ends_with('Z')), "{}", lines[3]);
        let ring = ev.since(0).0;
        assert_eq!(ring.iter().map(|e| e.level).collect::<Vec<_>>(), ["info", "warn"], "the refusal said once a minute");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

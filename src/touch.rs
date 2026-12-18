//! `gate touch`: tells serve a copy is in use (`POST /gate/activity/touch`, design
//! shared-studios.md part 3). It prints nothing and always exits 0: a Claude Code hook
//! (`gate touch --hook`, documented in docs/agents.md, never installed by gate) runs it before
//! each Studio MCP call, and a hook must never fail or slow that call more than it has to.

use crate::requester::Requester;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

/// The most stdin `--hook` reads.
pub const HOOK_MAX: u64 = 1 << 20;
/// The most `names` one touch sends.
const NAMES_MAX: usize = 8;

/// The touch body for `gate touch [<copy>] [--studio-id]` run by hand.
pub fn plain_body(copy: Option<&str>, studio_id: Option<&str>, cwd: Option<&Path>, env: &dyn Fn(&str) -> Option<String>) -> Value {
    let by = Requester::from_vars(cwd, env);
    let mut b = json!({"requester": by});
    if let Some(c) = copy.filter(|c| !c.is_empty()) {
        b["copy"] = json!(c);
    }
    if let Some(s) = studio_id.filter(|s| !s.is_empty()) {
        b["studioId"] = json!(s);
    }
    if let Some(c) = cwd {
        b["cwd"] = json!(c.to_string_lossy());
    }
    b
}

/// The touch body for `--hook`, from Claude Code's hook input (`session_id`, `cwd`,
/// `hook_event_name`, `tool_name`, `tool_input`, `tool_response`; each optional). None when
/// the input isn't a JSON object.
pub fn hook_body(input: &[u8], env: &dyn Fn(&str) -> Option<String>) -> Option<Value> {
    let h: Value = serde_json::from_slice(input).ok()?;
    let h = h.as_object()?;
    let s = |k: &str| h.get(k).and_then(Value::as_str).filter(|v| !v.is_empty()).map(String::from);
    let cwd = s("cwd");
    let session = s("session_id");
    // the hook's own session first: it is the one that made the call
    let env = |k: &str| match k {
        "GATE_SESSION" => session.clone().or_else(|| env(k)),
        _ => env(k),
    };
    let mut b = plain_body(None, None, cwd.as_deref().map(Path::new), &env);
    let tool = s("tool_name");
    if let Some(t) = &tool {
        b["tool"] = json!(t);
    }
    let input = h.get("tool_input").cloned().unwrap_or(Value::Null);
    if let Some(id) = ["studio_id", "studioId"].iter().find_map(|k| input.get(*k).and_then(Value::as_str).filter(|v| !v.is_empty())) {
        b["studioId"] = json!(id);
    }
    let mut names = vec![];
    strings(&input, &mut |t| {
        if names.len() < NAMES_MAX && crate::copies::copy_of_name(t).is_some() && !names.iter().any(|n| n == t) {
            names.push(cut(t));
        }
    });
    if !names.is_empty() {
        b["names"] = json!(names);
    }
    let post = s("hook_event_name").as_deref() == Some("PostToolUse");
    if post && tool.as_deref().is_some_and(|t| t.ends_with("list_roblox_studios")) {
        let learn = learn_pairs(h.get("tool_response").unwrap_or(&Value::Null));
        if !learn.is_empty() {
            b["learn"] = json!(learn);
        }
    }
    Some(b)
}

fn cut(t: &str) -> String {
    t.chars().take(300).collect()
}

/// Calls `f` on every string in `v`, at most a few levels down.
fn strings(v: &Value, f: &mut dyn FnMut(&str)) {
    fn walk(v: &Value, depth: u32, f: &mut dyn FnMut(&str)) {
        if depth > 6 {
            return;
        }
        match v {
            Value::String(s) => f(s),
            Value::Array(a) => a.iter().for_each(|x| walk(x, depth + 1, f)),
            Value::Object(o) => o.values().for_each(|x| walk(x, depth + 1, f)),
            _ => {}
        }
    }
    walk(v, 0, f);
}

/// `list_roblox_studios`' answer as `{studioId, name}` pairs: every object with an `id` whose
/// `name` or `file` holds `gate-<id>.rbxl` (a copy's Studio; `name` is the one that does), and
/// every one with no such name that shows it is a place of Roblox's (`placeId`, or
/// `persistedToCloud: true`: the person's own Studio), which serve learns as no copy's, so an MCP
/// call to it touches nothing. A row that shows neither is skipped (serve keeps its `cwd`
/// fallback for it). Text content items are read as JSON first. Best effort: the shape is
/// Studio MCP's (seen 12-17: `{"studios": [{"id", "name", "file"?, "placeId"?,
/// "persistedToCloud", ...}]}` in a text item).
pub fn learn_pairs(resp: &Value) -> Vec<Value> {
    let mut out = vec![];
    fn walk(v: &Value, depth: u32, out: &mut Vec<Value>) {
        if depth > 8 || out.len() >= 64 {
            return;
        }
        match v {
            Value::String(s) => {
                let t = s.trim_start();
                if t.starts_with('{') || t.starts_with('[') {
                    if let Ok(inner) = serde_json::from_str::<Value>(s) {
                        walk(&inner, depth + 1, out);
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, depth + 1, out)),
            Value::Object(o) => {
                let id = o.get("id").and_then(|i| i.as_str().map(String::from).or_else(|| i.as_u64().map(|n| n.to_string())));
                if let Some(id) = id {
                    let s = |k: &str| o.get(k).and_then(Value::as_str);
                    let copy = [s("name"), s("file")].into_iter().flatten().find(|n| crate::copies::copy_of_name(n).is_some());
                    let roblox = o.get("placeId").is_some_and(|p| !p.is_null()) || o.get("persistedToCloud") == Some(&Value::Bool(true));
                    if let Some(name) = copy {
                        out.push(json!({"studioId": id, "name": cut(name)}));
                        return;
                    }
                    if roblox && s("name").is_some() {
                        out.push(json!({"studioId": id, "name": cut(s("name").unwrap_or_default())}));
                        return;
                    }
                }
                o.values().for_each(|x| walk(x, depth + 1, out));
            }
            _ => {}
        }
    }
    walk(resp, 0, &mut out);
    out
}

/// One POST of `body` to serve on 127.0.0.1:`port`, a 1 s limit on connect and on the answer.
/// Every error is ignored: the caller exits 0 whatever happens.
pub fn send(port: u16, body: &Value) {
    let limit = Duration::from_secs(1);
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), limit) else { return };
    let _ = s.set_read_timeout(Some(limit));
    let _ = s.set_write_timeout(Some(limit));
    let b = body.to_string();
    let head = format!("POST /gate/activity/touch HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", b.len());
    if s.write_all(head.as_bytes()).and_then(|_| s.write_all(b.as_bytes())).is_err() {
        return;
    }
    let mut sink = vec![];
    let _ = s.take(64 * 1024).read_to_end(&mut sink);
}

/// `gate touch` itself: builds the body (from stdin with `hook`) and sends it.
pub fn run(copy: Option<&str>, studio_id: Option<&str>, hook: bool, port: u16) {
    let env = |k: &str| std::env::var(k).ok();
    let body = if hook {
        let mut input = vec![];
        let _ = std::io::stdin().take(HOOK_MAX).read_to_end(&mut input);
        match hook_body(&input, &env) {
            Some(mut b) => {
                if let Some(c) = copy.filter(|c| !c.is_empty()) {
                    b["copy"] = json!(c);
                }
                b
            }
            None => return,
        }
    } else {
        plain_body(copy, studio_id, std::env::current_dir().ok().as_deref(), &env)
    };
    send(port, &body);
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hook_sends_its_session_cwd_studio_id_names_and_learns_copies_from_the_list() {
        let env = |_: &str| None;
        let pre = json!({
            "session_id": "abcdef1234", "cwd": "C:/w/gym", "hook_event_name": "PreToolUse",
            "tool_name": "mcp__Roblox_Studio__execute_luau",
            "tool_input": {"studio_id": "S1", "code": "print('gate-gym.rbxl')", "deep": {"x": ["see gate-arena.rbxl"]}},
        });
        let b = hook_body(pre.to_string().as_bytes(), &env).unwrap();
        assert_eq!(b["requester"]["session"], "abcdef1234");
        assert_eq!(b["cwd"], "C:/w/gym");
        assert_eq!(b["tool"], "mcp__Roblox_Studio__execute_luau");
        assert_eq!(b["studioId"], "S1");
        assert_eq!(b["names"].as_array().unwrap().len(), 2);
        assert!(b.get("learn").is_none());
        // the shapes Studio MCP answered with (12-17): a copy's row, the person's Team Create
        // Studio, plus a copy named only by its file and a row that shows neither
        let studios = json!({"studios": [
            {"id": "S1", "mode": "Edit", "name": "gate-gym.rbxl", "file": "C:/x/gate-gym.rbxl", "persistedToCloud": false},
            {"id": "S2", "mode": "Edit", "name": "Gateway Extraction (placeId: 105514483281054)", "persistedToCloud": true, "placeId": 105514483281054u64},
            {"id": "S3", "name": "Copy", "file": "C:/y/gate-arena.rbxl"},
            {"id": "S4", "name": "Untitled"},
        ]});
        let post = json!({
            "hook_event_name": "PostToolUse", "tool_name": "mcp__Roblox_Studio__list_roblox_studios",
            "tool_response": [{"type": "text", "text": studios.to_string()}],
        });
        let b = hook_body(post.to_string().as_bytes(), &env).unwrap();
        assert_eq!(
            b["learn"],
            json!([
                {"studioId": "S1", "name": "gate-gym.rbxl"},
                {"studioId": "S2", "name": "Gateway Extraction (placeId: 105514483281054)"},
                {"studioId": "S3", "name": "C:/y/gate-arena.rbxl"},
            ]),
            "the person's own Studio is learned as no copy's; a row that shows neither is left to cwd"
        );
        assert!(hook_body(b"not json", &env).is_none());
        assert!(hook_body(b"[1]", &env).is_none());
    }
}

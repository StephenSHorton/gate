//! Who asks for a Studio (design `docs/design/shared-studios.md`, "Built: queue and idle reclaim",
//! part 1). The CLI sends one with every Studio-related request (`"requester": {...}`); serve
//! reads it with `#[serde(default)]`, so older CLIs and the plugin, which send none, keep working.
//! Pure apart from reading the environment in [`Requester::from_env`].

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Env var: a session id the harness gives (else Claude Code's own `CLAUDE_CODE_SESSION_ID`).
pub const SESSION_ENV: &str = "GATE_SESSION";
/// Env var Claude Code sets for its tools' processes.
pub const CLAUDE_SESSION_ENV: &str = "CLAUDE_CODE_SESSION_ID";
/// Env var: a name the agent or its harness gives itself.
pub const AGENT_ENV: &str = "GATE_AGENT";
/// Env var: a card ref (a Hearth card, say) the work belongs to.
pub const CARD_ENV: &str = "GATE_CARD";

/// The longest a requester's value may be; longer ones are cut.
const MAX_LEN: usize = 200;

/// What a request with no requester shows as.
pub const OLDER_CLI: &str = "an older gate CLI";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Requester {
    /// The CLI's working folder (canonical). Serve maps it to a registered copy's worktree by
    /// lexical longest prefix; no git is run for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    /// `GATE_SESSION`, else `CLAUDE_CODE_SESSION_ID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// `GATE_AGENT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// `GATE_CARD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The CLI's gate version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<String>,
}

/// A value as the requester keeps it: trimmed, cut to [`MAX_LEN`] characters, empty = absent.
fn clean(v: Option<String>) -> Option<String> {
    let v = v?;
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    Some(v.chars().take(MAX_LEN).collect())
}

impl Requester {
    /// The CLI side: `cwd` (canonicalized where it can be) and the env vars.
    pub fn from_env(cwd: Option<&Path>) -> Requester {
        Requester::from_vars(cwd, |k| std::env::var(k).ok())
    }

    /// [`Requester::from_env`] with the environment injected (tests).
    pub fn from_vars(cwd: Option<&Path>, env: impl Fn(&str) -> Option<String>) -> Requester {
        let cwd = cwd.map(|c| std::fs::canonicalize(c).unwrap_or_else(|_| c.to_path_buf())).map(|c| PathBuf::from(strip_verbatim(&c.to_string_lossy())));
        Requester {
            cwd,
            session: clean(env(SESSION_ENV)).or_else(|| clean(env(CLAUDE_SESSION_ENV))),
            agent: clean(env(AGENT_ENV)),
            card: clean(env(CARD_ENV)),
            pid: Some(std::process::id()),
            gate: Some(env!("CARGO_PKG_VERSION").to_string()),
        }
    }

    /// Reads `v["requester"]` (absent or unreadable: None, as from an older CLI). Each value is
    /// cleaned as the CLI would have.
    pub fn of(v: &Value) -> Option<Requester> {
        let r: Requester = serde_json::from_value(v.get("requester")?.clone()).ok()?;
        let r = Requester {
            cwd: r.cwd.filter(|c| !c.as_os_str().is_empty()),
            session: clean(r.session),
            agent: clean(r.agent),
            card: clean(r.card),
            pid: r.pid,
            gate: clean(r.gate),
        };
        (r != Requester::default()).then_some(r)
    }

    /// What logs and JSON show: `agent`, else `card <card>`, else `session <first 8>`, else the
    /// worktree folder's name, else `pid <n>`.
    pub fn label(&self) -> String {
        if let Some(a) = &self.agent {
            return a.clone();
        }
        if let Some(c) = &self.card {
            return format!("card {c}");
        }
        if let Some(s) = &self.session {
            return format!("session {}", s.chars().take(8).collect::<String>());
        }
        if let Some(name) = self.cwd.as_deref().and_then(Path::file_name) {
            return name.to_string_lossy().into_owned();
        }
        if let Some(p) = self.pid {
            return format!("pid {p}");
        }
        OLDER_CLI.into()
    }

    /// The requester as the queue JSON shows it.
    pub fn json(&self) -> Value {
        json!({
            "label": self.label(), "worktree": self.cwd.as_deref().map(crate::copies::display_path),
            "session": self.session, "agent": self.agent, "card": self.card, "pid": self.pid,
        })
    }
}

/// The label of an optional requester ([`OLDER_CLI`] for none).
pub fn label_of(r: Option<&Requester>) -> String {
    r.map(Requester::label).unwrap_or_else(|| OLDER_CLI.into())
}

/// `\\?\C:\x` as `C:\x`: what `canonicalize` gives on Windows, not what people read.
fn strip_verbatim(p: &str) -> String {
    p.strip_prefix(r"\\?\UNC\").map(|r| format!(r"\\{r}")).or_else(|| p.strip_prefix(r"\\?\").map(String::from)).unwrap_or_else(|| p.to_string())
}

/// A path for lexical comparison: no verbatim prefix, `/` as `\`, lower case, no trailing slash.
pub fn norm_path(p: &Path) -> String {
    let s = strip_verbatim(&p.to_string_lossy()).replace('/', "\\").to_lowercase();
    s.trim_end_matches('\\').to_string()
}

/// Whether `inner` is `outer` or under it, lexically ([`norm_path`] on both sides).
pub fn is_under(inner: &Path, outer: &Path) -> bool {
    let (i, o) = (norm_path(inner), norm_path(outer));
    !o.is_empty() && (i == o || i.starts_with(&format!("{o}\\")))
}

/// Of `(id, worktree)` pairs, the one whose worktree holds `cwd` with the longest path.
pub fn by_cwd<'a>(cwd: &Path, worktrees: impl IntoIterator<Item = (&'a str, &'a Path)>) -> Option<String> {
    worktrees.into_iter().filter(|(_, w)| is_under(cwd, w)).max_by_key(|(_, w)| norm_path(w).len()).map(|(id, _)| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn label_prefers_agent_then_card_then_session_then_worktree() {
        let cwd = std::env::temp_dir().join("gate-requester-wt");
        let all = Requester::from_vars(Some(&cwd), env(&[(AGENT_ENV, "lead"), (CARD_ENV, "horton#1"), (CLAUDE_SESSION_ENV, "816c7a50-aaaa")]));
        assert_eq!(all.label(), "lead");
        let card = Requester { agent: None, ..all.clone() };
        assert_eq!(card.label(), "card horton#1");
        let session = Requester { card: None, ..card.clone() };
        assert_eq!(session.label(), "session 816c7a50");
        let folder = Requester { session: None, ..session.clone() };
        assert_eq!(folder.label(), "gate-requester-wt");
        let pid = Requester { cwd: None, ..folder.clone() };
        assert_eq!(pid.label(), format!("pid {}", std::process::id()));
        assert_eq!(label_of(None), OLDER_CLI);
        // GATE_SESSION wins over Claude Code's; empty values count as absent; long ones are cut
        let r = Requester::from_vars(None, env(&[(SESSION_ENV, "mine"), (CLAUDE_SESSION_ENV, "claude"), (AGENT_ENV, "  "), (CARD_ENV, &"x".repeat(500))]));
        assert_eq!(r.session.as_deref(), Some("mine"));
        assert_eq!(r.agent, None);
        assert_eq!(r.card.as_ref().map(|c| c.len()), Some(MAX_LEN));
        // serve reads it back, and a body without one is an older CLI
        let v = json!({"requester": r});
        assert_eq!(Requester::of(&v), Some(r.clone()));
        assert_eq!(Requester::of(&json!({"id": "x"})), None);
        assert_eq!(Requester::of(&json!({"requester": "junk"})), None);
    }

    #[test]
    fn cwd_maps_to_the_longest_worktree_lexically() {
        let a = PathBuf::from(r"C:\Users\x\proj");
        let b = PathBuf::from("C:/Users/x/proj/wt/gym");
        let list = [("main", a.as_path()), ("gym", b.as_path())];
        assert_eq!(by_cwd(Path::new(r"\\?\C:\USERS\x\proj\wt\gym\src"), list), Some("gym".into()));
        assert_eq!(by_cwd(Path::new(r"C:\Users\x\proj\other"), list), Some("main".into()));
        assert_eq!(by_cwd(Path::new(r"C:\Users\x\projector"), list), None);
    }
}

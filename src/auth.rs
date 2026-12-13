//! Signing in with Roblox (OAuth 2.0 authorization code + PKCE, as a public client with no
//! secret): `login` runs the browser sign-in against a one-shot listener on 127.0.0.1 (never
//! another address: no firewall prompt) and stores the tokens in a `TokenStore`.
//!
//! Keeping, renewing and using the sign-in is the crate `gate-auth` (`auth/`), which gate-view
//! uses too; all of it is re-exported here.

pub use gate_auth::*;

use base64::Engine;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

/// The gate OAuth app's client id (registered on the Creator Dashboard);
/// `--client-id`, `GATE_OAUTH_CLIENT_ID` or `~/.gate/config` / `~/.gate/.env` override it. Client ids are public.
pub const GATE_OAUTH_CLIENT_ID: &str = "2137018777191351035";

/// Where the login listener waits for Roblox's redirect: `http://localhost:<port>/callback`.
/// The redirect URI must be registered with the app exactly, port included.
pub const DEFAULT_LOGIN_PORT: u16 = 34881;

/// `openid profile` name the user; `legacy-asset:manage` downloads places (asset delivery);
/// `asset:read` lists a place's saved versions.
pub const SCOPES: &str = "openid profile legacy-asset:manage asset:read";

/// How long `gate login` waits for the browser.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// Unix seconds as `2026-12-03T21:51:00Z`.
pub fn iso(t: u64) -> String {
    let days = (t / 86400) as i64;
    let s = t % 86400;
    // days since 1970-01-01 to a civil date (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

/// `2026-12-03T21:51:00Z` (fractional seconds and a `+00:00` offset allowed, as Roblox writes
/// `createTime`) as Unix seconds; None for anything else. The inverse of [`iso`].
pub fn parse_iso(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r)?.parse().ok() };
    let (y, m, d, hh, mm, ss) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    let mut rest = &s[19..];
    if let Some(r) = rest.strip_prefix('.') {
        rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    if rest != "Z" && rest != "+00:00" {
        return None;
    }
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // civil date to days since 1970-01-01 (Howard Hinnant's algorithm)
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86400 + hh * 3600 + mm * 60 + ss).ok()
}

// ---------------------------------------------------------------------------------------------
// The app

/// Where a setting came from, for messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Flag,
    Env,
    Config,
    BuiltIn,
}

/// The client id: `--client-id`, else env `GATE_OAUTH_CLIENT_ID`, else `GATE_OAUTH_CLIENT_ID=`
/// in `~/.gate/config`, else the built-in constant. `None` when all are empty.
pub fn client_id(flag: Option<&str>, env: &dyn Fn(&str) -> Option<String>, config: Option<&str>) -> Option<(String, Source)> {
    let clean = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    flag.and_then(clean)
        .map(|v| (v, Source::Flag))
        .or_else(|| env("GATE_OAUTH_CLIENT_ID").as_deref().and_then(clean).map(|v| (v, Source::Env)))
        .or_else(|| config.and_then(|c| parse_dotenv(c, "GATE_OAUTH_CLIENT_ID")).map(|v| (v, Source::Config)))
        .or_else(|| clean(GATE_OAUTH_CLIENT_ID).map(|v| (v, Source::BuiltIn)))
}

pub fn no_client_id_message(port: u16) -> String {
    format!(
        "gate has no Roblox OAuth app client id yet. Pass --client-id <id>, set GATE_OAUTH_CLIENT_ID, or put GATE_OAUTH_CLIENT_ID=<id> in {}. \
         The app (Creator Dashboard > OAuth 2.0 Apps) needs the redirect URL {} and the scopes {SCOPES}; see README \"Signing in\". \
         Until then downloads use an API key (ROBLOX_API_KEY)",
        gate_dir().map(|d| d.join("config").display().to_string()).unwrap_or_else(|| "~/.gate/config".into()),
        redirect_uri(port)
    )
}

pub fn redirect_uri(port: u16) -> String {
    format!("http://localhost:{port}/callback")
}

// ---------------------------------------------------------------------------------------------
// PKCE, state, URLs

/// RFC 7636 S256: `BASE64URL(SHA256(ASCII(verifier)))`.
pub fn pkce_challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Percent-encodes everything but RFC 3986 unreserved characters.
pub fn pct(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

fn unpct(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `a=1&b=x%20y` to pairs, decoded.
pub fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (unpct(k), unpct(v))
        })
        .collect()
}

fn query_get<'a>(q: &'a [(String, String)], k: &str) -> Option<&'a str> {
    q.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str())
}

pub fn authorize_url(ep: &Endpoints, client_id: &str, redirect: &str, scope: &str, state: &str, challenge: &str) -> String {
    let params = [
        ("client_id", client_id),
        ("redirect_uri", redirect),
        ("scope", scope),
        ("response_type", "code"),
        ("state", state),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
    ];
    let q: Vec<String> = params.iter().map(|(k, v)| format!("{k}={}", pct(v))).collect();
    format!("{}?{}", ep.authorize(), q.join("&"))
}

/// What the redirect to the callback carried.
#[derive(Debug, PartialEq, Eq)]
pub enum Callback {
    Code(String),
    /// Roblox sent `error` (the user said no, or the request was bad).
    Denied { error: String, description: String },
    /// `state` missing or not ours: a stale tab or someone else's link.
    BadState,
    /// Neither a code nor an error.
    Empty,
}

/// Reads the callback's query, checking `state` first.
pub fn check_callback(query: &str, state: &str) -> Callback {
    let q = parse_query(query);
    if query_get(&q, "state") != Some(state) {
        return Callback::BadState;
    }
    if let Some(e) = query_get(&q, "error") {
        return Callback::Denied { error: e.to_string(), description: query_get(&q, "error_description").unwrap_or("").to_string() };
    }
    match query_get(&q, "code") {
        Some(c) if !c.is_empty() => Callback::Code(c.to_string()),
        _ => Callback::Empty,
    }
}

// ---------------------------------------------------------------------------------------------
// Login

pub struct LoginOptions {
    pub client: Client,
    /// 0 picks a free port (tests only: the redirect must be registered exactly).
    pub port: u16,
    pub timeout: Duration,
    pub scope: String,
}

fn page(title: &str, body: &str) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>gate: {t}</title></head>\
         <body style=\"font-family:system-ui,sans-serif;max-width:32rem;margin:4rem auto;line-height:1.5\">\
         <h1 style=\"font-size:1.4rem\">{t}</h1><p>{b}</p></body></html>",
        t = esc(title),
        b = esc(body)
    );
    tiny_http::Response::from_data(html.into_bytes())
        .with_header(tiny_http::Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap())
}

/// Signs in with Roblox in the browser and stores the tokens.
///
/// Binds `127.0.0.1:<port>` (only that), hands the authorize URL to `open` (the browser; tests
/// pass a fake that plays the browser), waits for Roblox's redirect to `/callback`, checks
/// `state`, swaps the code for tokens with the PKCE verifier (no client secret), asks
/// `/v1/userinfo` who signed in, saves, and shows the tab a short page.
pub fn login(ep: &Endpoints, opts: &LoginOptions, store: &dyn TokenStore, open: &dyn Fn(&str) -> Result<(), String>, say: &dyn Fn(&str)) -> Result<Tokens, String> {
    let server = tiny_http::Server::http(("127.0.0.1", opts.port)).map_err(|e| {
        format!(
            "can't listen on 127.0.0.1:{}: {e}. Something else is using the port: close it, or pass --port <n> (the app must have http://localhost:<n>/callback registered too)",
            opts.port
        )
    })?;
    let port = server.server_addr().to_ip().map(|a| a.port()).unwrap_or(opts.port);
    let redirect = redirect_uri(port);
    let verifier = random_token(32);
    let state = random_token(16);
    let url = authorize_url(ep, &opts.client.id, &redirect, &opts.scope, &state, &pkce_challenge(&verifier));
    say(&format!("Opening Roblox sign-in in your browser. If it doesn't open, visit:\n  {url}"));
    if let Err(e) = open(&url) {
        say(&format!("(couldn't open a browser: {e}; open the link above yourself)"));
    }
    say(&format!("Waiting for the sign-in (up to {} minutes)...", opts.timeout.as_secs().div_ceil(60)));

    let deadline = Instant::now() + opts.timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!(
                "no sign-in came back within {} minutes. Run gate login again and finish the sign-in in the browser (the link is printed if the browser didn't open)",
                opts.timeout.as_secs().div_ceil(60)
            ));
        }
        let req = match server.recv_timeout(left.min(Duration::from_secs(1))) {
            Ok(Some(r)) => r,
            Ok(None) => continue,
            Err(e) => return Err(format!("login listener failed: {e}")),
        };
        let (path, query) = req.url().split_once('?').unwrap_or((req.url(), ""));
        if path != "/callback" {
            let _ = req.respond(page("Waiting for Roblox", "gate is waiting for the Roblox sign-in to finish.").with_status_code(404));
            continue;
        }
        match check_callback(query, &state) {
            Callback::BadState => {
                let _ = req.respond(
                    page("Sign-in not accepted", "This sign-in link doesn't belong to the gate login that is running. Run gate login again.")
                        .with_status_code(400),
                );
                return Err("the sign-in came back with the wrong state (a stale browser tab, or a link from another login). Run gate login again".into());
            }
            Callback::Empty => {
                let _ = req.respond(page("Sign-in not accepted", "Roblox sent no code. Run gate login again.").with_status_code(400));
                return Err("Roblox redirected back without a code. Run gate login again".into());
            }
            Callback::Denied { error, description } => {
                let what = if error == "access_denied" { "you didn't allow gate (access_denied)".to_string() } else { format!("{error}: {description}") };
                let _ = req.respond(page("Sign-in cancelled", &format!("Roblox said: {what}. You can close this tab.")));
                return Err(format!("Roblox didn't sign you in: {what}. Run gate login again and choose Allow"));
            }
            Callback::Code(code) => {
                let mut t = match exchange_code(ep, &opts.client, &code, &verifier) {
                    Ok(t) => t,
                    Err(e) => {
                        let _ = req.respond(page("Sign-in failed", &format!("gate couldn't finish signing in: {e}. Run gate login again.")).with_status_code(502));
                        return Err(format!("couldn't swap the sign-in code for tokens: {e}. Run gate login again"));
                    }
                };
                fill_user(ep, &mut t);
                if let Err(e) = store.save(&t) {
                    let _ = req.respond(page("Sign-in failed", "gate signed in but couldn't save the sign-in. See the terminal.").with_status_code(500));
                    return Err(format!("signed in, but couldn't save the tokens: {e}"));
                }
                let who = t.user_name.clone().map(|n| format!(" as {n}")).unwrap_or_default();
                let _ = req.respond(page("Signed in", &format!("gate is signed in to Roblox{who}. You can close this tab.")));
                return Ok(t);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_rfc7636_vector() {
        // RFC 7636 appendix B
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn verifier_shape() {
        let v = random_token(32);
        assert_eq!(v.len(), 43);
        assert!(v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert_ne!(v, random_token(32));
    }

    #[test]
    fn authorize_url_carries_everything() {
        let ep = Endpoints::default();
        let u = authorize_url(&ep, "123", "http://localhost:34881/callback", SCOPES, "st", "ch");
        assert!(u.starts_with("https://apis.roblox.com/oauth/v1/authorize?"));
        let q = parse_query(u.split_once('?').unwrap().1);
        assert_eq!(query_get(&q, "client_id"), Some("123"));
        assert_eq!(query_get(&q, "redirect_uri"), Some("http://localhost:34881/callback"));
        assert_eq!(query_get(&q, "scope"), Some("openid profile legacy-asset:manage asset:read"));
        assert_eq!(query_get(&q, "response_type"), Some("code"));
        assert_eq!(query_get(&q, "state"), Some("st"));
        assert_eq!(query_get(&q, "code_challenge"), Some("ch"));
        assert_eq!(query_get(&q, "code_challenge_method"), Some("S256"));
        assert!(u.contains("scope=openid%20profile%20legacy-asset%3Amanage%20asset%3Aread"));
        assert!(!u.contains("client_secret"));
    }

    #[test]
    fn callback_checks_state_first() {
        assert_eq!(check_callback("code=abc&state=s1", "s1"), Callback::Code("abc".into()));
        assert_eq!(check_callback("code=abc&state=s2", "s1"), Callback::BadState);
        assert_eq!(check_callback("code=abc", "s1"), Callback::BadState);
        assert_eq!(check_callback("error=access_denied&error_description=no%20thanks&state=s2", "s1"), Callback::BadState);
        assert_eq!(
            check_callback("error=access_denied&error_description=no+thanks&state=s1", "s1"),
            Callback::Denied { error: "access_denied".into(), description: "no thanks".into() }
        );
        assert_eq!(check_callback("state=s1", "s1"), Callback::Empty);
    }

    #[test]
    fn query_decoding() {
        assert_eq!(parse_query("a=x%2By&b=%E2%9C%93&c&d=50%"), vec![
            ("a".into(), "x+y".into()),
            ("b".into(), "\u{2713}".into()),
            ("c".into(), "".into()),
            ("d".into(), "50%".into())
        ]);
        assert_eq!(unpct(&pct("a b:/?&=é")), "a b:/?&=é");
    }

    #[test]
    fn client_id_order() {
        let env_set = |k: &str| (k == "GATE_OAUTH_CLIENT_ID").then(|| "from-env".to_string());
        let env_none = |_: &str| None;
        let cfg = "GATE_OAUTH_CLIENT_ID=from-config\n";
        assert_eq!(client_id(Some("flag"), &env_set, Some(cfg)), Some(("flag".into(), Source::Flag)));
        assert_eq!(client_id(None, &env_set, Some(cfg)), Some(("from-env".into(), Source::Env)));
        assert_eq!(client_id(Some("  "), &env_none, Some(cfg)), Some(("from-config".into(), Source::Config)));
        let built_in = client_id(None, &env_none, None);
        assert_eq!(built_in.is_some(), !GATE_OAUTH_CLIENT_ID.is_empty());
    }

    #[test]
    fn iso_dates() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_796_336_100), "2026-12-03T22:15:00Z");
        assert_eq!(iso(951_782_400), "2000-02-29T00:00:00Z");
        for t in [0, 951_782_400, 1_796_336_100, 1_796_336_159] {
            assert_eq!(parse_iso(&iso(t)), Some(t));
        }
        assert_eq!(parse_iso("2026-12-03T22:15:00.123456Z"), Some(1_796_336_100));
        assert_eq!(parse_iso("2026-12-03T22:15:00+00:00"), Some(1_796_336_100));
        assert_eq!(parse_iso("2026-12-03T22:15:00+02:00"), None);
        assert_eq!(parse_iso("yesterday"), None);
    }
}

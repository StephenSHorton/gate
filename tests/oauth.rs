//! Sign-in, refresh and place download against a mock Roblox (OAuth, asset delivery, versions,
//! CDN) on 127.0.0.1 (never another address: no firewall prompt). The browser is faked by an
//! opener that GETs the callback itself; tokens go to a temp file or memory, never the real
//! credential store.

use gate::auth::{self, Auth, Client, Credential, Endpoints, FileStore, LoginOptions, MemStore, TokenError, TokenStore, Tokens};
use gate::place::{self, DownloadError};
use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

static N: AtomicU32 = AtomicU32::new(0);

fn temp_dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("gate-oauth-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

const PLACE_FILE: &[u8] = b"<roblox!\x89\xff\r\n\x1a\n rest of a binary place";

#[derive(Default)]
struct State {
    /// code_challenge from the authorize URL, as the browser saw it
    challenge: Option<String>,
    /// the refresh token that still works; every other one is spent
    live_refresh: Option<String>,
    generation: u32,
    secrets_seen: u32,
    revoked: Vec<String>,
    cdn_saw_credential: bool,
}

struct Mock {
    base: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Mock {
    fn endpoints(&self) -> Endpoints {
        Endpoints { oauth: format!("{}/oauth", self.base), apis: self.base.clone() }
    }
}

fn form(body: &str) -> Vec<(String, String)> {
    auth::parse_query(body)
}

fn field<'a>(f: &'a [(String, String)], k: &str) -> Option<&'a str> {
    f.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str())
}

fn respond_json(req: tiny_http::Request, code: u16, v: Value) {
    let r = tiny_http::Response::from_string(v.to_string())
        .with_status_code(code)
        .with_header(tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap());
    let _ = req.respond(r);
}

fn header(req: &tiny_http::Request, name: &'static str) -> Option<String> {
    req.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.to_string())
}

fn start_mock() -> Mock {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr().to_ip().unwrap());
    let state = Arc::new(Mutex::new(State::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let (st, s2, b2) = (state.clone(), stop.clone(), base.clone());
    let handle = std::thread::spawn(move || {
        while !s2.load(Ordering::SeqCst) {
            let Ok(Some(mut req)) = server.recv_timeout(Duration::from_millis(50)) else { continue };
            let mut body = String::new();
            let _ = req.as_reader().read_to_string(&mut body);
            let url = req.url().to_string();
            let (path, _query) = url.split_once('?').unwrap_or((&url, ""));
            let bearer = header(&req, "Authorization");
            let api_key = header(&req, "x-api-key");
            let authed = bearer.as_deref().is_some_and(|b| b.starts_with("Bearer at")) || api_key.as_deref() == Some("good-key");
            let mut s = st.lock().unwrap();
            match (req.method().as_str(), path) {
                ("POST", "/oauth/v1/token") => {
                    let f = form(&body);
                    if field(&f, "client_secret").is_some() {
                        s.secrets_seen += 1;
                    }
                    if field(&f, "client_id") != Some("test-client") {
                        drop(s);
                        respond_json(req, 401, json!({"error": "invalid_client"}));
                        continue;
                    }
                    let ok = match field(&f, "grant_type") {
                        Some("authorization_code") => {
                            let verifier = field(&f, "code_verifier").unwrap_or("");
                            field(&f, "code") == Some("good-code") && s.challenge.as_deref() == Some(auth::pkce_challenge(verifier).as_str())
                        }
                        Some("refresh_token") => field(&f, "refresh_token").is_some() && field(&f, "refresh_token") == s.live_refresh.as_deref(),
                        _ => false,
                    };
                    if !ok {
                        drop(s);
                        respond_json(req, 400, json!({"error": "invalid_grant", "error_description": "spent or wrong"}));
                        continue;
                    }
                    s.generation += 1;
                    let g = s.generation;
                    s.live_refresh = Some(format!("rt{g}"));
                    drop(s);
                    respond_json(
                        req,
                        200,
                        json!({"access_token": format!("at{g}"), "refresh_token": format!("rt{g}"), "id_token": "x.y.z",
                               "token_type": "Bearer", "expires_in": 899, "scope": auth::SCOPES}),
                    );
                }
                ("GET", "/oauth/v1/userinfo") => {
                    drop(s);
                    if bearer.as_deref().is_some_and(|b| b.starts_with("Bearer at")) {
                        respond_json(req, 200, json!({"sub": "42", "name": "Tester", "nickname": "Tester", "preferred_username": "tester"}));
                    } else {
                        respond_json(req, 401, json!({"error": "unauthorized"}));
                    }
                }
                ("POST", "/oauth/v1/token/revoke") => {
                    let f = form(&body);
                    s.revoked.push(field(&f, "token").unwrap_or("").to_string());
                    drop(s);
                    let _ = req.respond(tiny_http::Response::empty(200));
                }
                ("GET", p) if p.starts_with("/asset-delivery-api/v1/assetId/") => {
                    drop(s);
                    let id = p.trim_start_matches("/asset-delivery-api/v1/assetId/");
                    if !authed {
                        respond_json(req, 401, json!({"errors": [{"code": 401, "message": "Invalid API key"}]}));
                    } else if id == "409" {
                        // what Roblox really sends: 200 with the code in the body
                        respond_json(req, 200, json!({"assetTypeId": 0, "errors": [{"code": 409, "customErrorCode": 1, "message": "User is not authorized to access Asset."}], "requestId": "r"}));
                    } else if id == "77" {
                        // a pre-signed CDN link that fails
                        respond_json(req, 200, json!({"location": format!("{b2}/gone/77?sig=SIGNED-SECRET"), "requestId": "r"}));
                    } else if id == "403" {
                        respond_json(req, 403, json!({"errors": [{"code": 403, "message": "Forbidden"}]}));
                    } else {
                        respond_json(req, 200, json!({"location": format!("{b2}/cdn/{id}"), "requestId": "r"}));
                    }
                }
                ("GET", p) if p.starts_with("/assets/v1/assets/") && p.ends_with("/versions") => {
                    drop(s);
                    if authed {
                        respond_json(req, 200, json!({"assetVersions": [{"path": "assets/1/versions/18", "createTime": "2026-12-03T20:00:00Z"}], "nextPageToken": "n"}));
                    } else {
                        respond_json(req, 401, json!({}));
                    }
                }
                ("GET", p) if p.starts_with("/cdn/") => {
                    if bearer.is_some() || api_key.is_some() {
                        s.cdn_saw_credential = true;
                    }
                    drop(s);
                    let gz = header(&req, "Accept-Encoding").is_some_and(|a| a.contains("gzip"));
                    let resp = if gz {
                        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
                        e.write_all(PLACE_FILE).unwrap();
                        tiny_http::Response::from_data(e.finish().unwrap()).with_header(tiny_http::Header::from_bytes("Content-Encoding", "gzip").unwrap())
                    } else {
                        tiny_http::Response::from_data(PLACE_FILE.to_vec())
                    };
                    let _ = req.respond(resp);
                }
                _ => {
                    drop(s);
                    respond_json(req, 404, json!({"error": "not found"}));
                }
            }
        }
    });
    Mock { base, state, stop, handle: Some(handle) }
}

/// A fake browser: notes the PKCE challenge Roblox would see, then follows the redirect to the
/// callback with `code` and the state it was given (or `state_override`).
fn browser(mock: &Mock, code: &'static str, state_override: Option<&'static str>) -> impl Fn(&str) -> Result<(), String> {
    let st = mock.state.clone();
    move |url: &str| {
        let q = auth::parse_query(url.split_once('?').unwrap().1);
        let get = |k: &str| q.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("code_challenge_method"), "S256");
        assert!(!url.contains("client_secret"));
        st.lock().unwrap().challenge = Some(get("code_challenge"));
        let redirect = get("redirect_uri").replace("http://localhost:", "http://127.0.0.1:");
        let state = state_override.map(str::to_string).unwrap_or_else(|| get("state"));
        let target = format!("{redirect}?code={code}&state={}", auth::pct(&state));
        std::thread::spawn(move || {
            let _ = ureq::get(&target).call();
        });
        Ok(())
    }
}

fn opts(timeout: Duration) -> LoginOptions {
    LoginOptions { client: Client { id: "test-client".into(), secret: None }, port: 0, timeout, scope: auth::SCOPES.into() }
}

#[test]
fn login_swaps_the_code_with_pkce_and_no_secret() {
    let mock = start_mock();
    let store = MemStore::default();
    let t = auth::login(&mock.endpoints(), &opts(Duration::from_secs(20)), &store, &browser(&mock, "good-code", None), &|_| {}).unwrap();
    assert_eq!(t.access_token, "at1");
    assert_eq!(t.refresh_token.as_deref(), Some("rt1"));
    assert_eq!(t.user_id.as_deref(), Some("42"));
    assert_eq!(t.user_name.as_deref(), Some("tester"));
    assert_eq!(t.client_id, "test-client");
    assert!(t.expires_at > auth::now() + 800);
    assert_eq!(store.load().unwrap(), Some(t));
    assert_eq!(mock.state.lock().unwrap().secrets_seen, 0, "a public client sends no secret");
}

#[test]
fn login_refuses_a_wrong_state() {
    let mock = start_mock();
    let store = MemStore::default();
    let e = auth::login(&mock.endpoints(), &opts(Duration::from_secs(20)), &store, &browser(&mock, "good-code", Some("forged")), &|_| {}).unwrap_err();
    assert!(e.contains("wrong state"), "{e}");
    assert_eq!(store.load().unwrap(), None);
}

#[test]
fn login_reports_a_bad_code() {
    let mock = start_mock();
    let store = MemStore::default();
    let e = auth::login(&mock.endpoints(), &opts(Duration::from_secs(20)), &store, &browser(&mock, "bad-code", None), &|_| {}).unwrap_err();
    assert!(e.contains("invalid_grant") && e.contains("gate login"), "{e}");
}

#[test]
fn login_times_out() {
    let mock = start_mock();
    let store = MemStore::default();
    let e = auth::login(&mock.endpoints(), &opts(Duration::from_secs(1)), &store, &|_| Ok(()), &|_| {}).unwrap_err();
    assert!(e.contains("no sign-in came back"), "{e}");
}

fn signed_in(expires_at: u64, refresh: &str) -> Tokens {
    Tokens {
        access_token: "at0".into(),
        refresh_token: Some(refresh.into()),
        expires_at,
        refreshed_at: auth::now(),
        scope: auth::SCOPES.into(),
        client_id: "test-client".into(),
        user_id: Some("42".into()),
        user_name: Some("tester".into()),
        display_name: None,
    }
}

#[test]
fn refresh_rotates_and_stores_every_new_token() {
    let mock = start_mock();
    let dir = temp_dir();
    let store = FileStore { path: dir.join("token.json") };
    mock.state.lock().unwrap().live_refresh = Some("rt0".into());
    store.save(&signed_in(auth::now(), "rt0")).unwrap();
    let a = Auth { ep: mock.endpoints(), store: &store, secret: None };

    let t1 = a.access_token().unwrap().unwrap();
    assert_eq!((t1.access_token.as_str(), t1.refresh_token.as_deref()), ("at1", Some("rt1")));
    assert_eq!(store.load().unwrap().unwrap().refresh_token.as_deref(), Some("rt1"));
    assert_eq!(t1.user_name.as_deref(), Some("tester"), "who signed in survives a refresh");
    assert!(!dir.join("token.lock").exists(), "lock released");

    // still fresh: no refresh
    assert_eq!(a.access_token().unwrap().unwrap().access_token, "at1");

    let mut t = store.load().unwrap().unwrap();
    t.expires_at = auth::now();
    store.save(&t).unwrap();
    let t2 = a.access_token().unwrap().unwrap();
    assert_eq!(t2.refresh_token.as_deref(), Some("rt2"));
    assert_eq!(mock.state.lock().unwrap().secrets_seen, 0);

    // a spent refresh token means signing in again, and the stale sign-in is dropped
    store.save(&signed_in(auth::now(), "rt1")).unwrap();
    match a.access_token() {
        Err(TokenError::Expired(m)) => assert!(m.contains("gate login"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(store.load().unwrap(), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn logout_revokes_the_refresh_token() {
    let mock = start_mock();
    let store = MemStore::default();
    store.save(&signed_in(auth::now() + 600, "rt9")).unwrap();
    let a = Auth { ep: mock.endpoints(), store: &store, secret: None };
    let (was, revoked) = a.logout().unwrap();
    assert!(was);
    assert!(matches!(revoked, Some(Ok(()))));
    assert_eq!(mock.state.lock().unwrap().revoked, vec!["rt9".to_string()]);
    assert_eq!(store.load().unwrap(), None);
    assert!(matches!(a.logout().unwrap(), (false, None)));
}

#[test]
fn download_as_the_signed_in_user() {
    let mock = start_mock();
    let dir = temp_dir();
    let cred = Credential::OAuth(signed_in(auth::now() + 600, "rt0"));
    let out = dir.join("sub").join("p.rbxl");
    let d = place::download(&mock.endpoints(), &cred, 1, None, &out).unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), PLACE_FILE);
    assert_eq!(d.format, "binary");
    assert_eq!(d.bytes, PLACE_FILE.len() as u64);
    assert_eq!(d.latest, Some(place::VersionInfo { version: 18, create_time: Some("2026-12-03T20:00:00Z".into()) }));
    assert!(!mock.state.lock().unwrap().cdn_saw_credential, "the CDN never gets the token");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn download_with_an_api_key_and_a_version() {
    let mock = start_mock();
    let dir = temp_dir();
    let cred = Credential::ApiKey { key: "good-key".into(), source: auth::KeySource::Env };
    let out = dir.join("v.rbxl");
    place::download(&mock.endpoints(), &cred, 7, Some(3), &out).unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), PLACE_FILE);
    assert!(!mock.state.lock().unwrap().cdn_saw_credential, "the CDN never gets the key");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn download_denied_is_exit_2_with_what_to_do() {
    let mock = start_mock();
    let dir = temp_dir();
    let out = dir.join("x.rbxl");
    let cred = Credential::OAuth(signed_in(auth::now() + 600, "rt0"));
    match place::download(&mock.endpoints(), &cred, 409, None, &out) {
        Err(e @ DownloadError::Denied { status: 409, .. }) => {
            assert_eq!(e.exit_code(), 2);
            let m = e.to_string();
            assert!(m.contains("Create and edit community experiences") && m.contains("not authorized"), "{m}");
        }
        other => panic!("{other:?}"),
    }
    assert!(!out.exists());

    match place::download(&mock.endpoints(), &cred, 403, None, &out) {
        Err(e @ DownloadError::Denied { status: 403, .. }) => assert!(e.to_string().contains("consent page"), "{e}"),
        other => panic!("{other:?}"),
    }

    let bad = Credential::ApiKey { key: "wrong".into(), source: auth::KeySource::Env };
    match place::download(&mock.endpoints(), &bad, 1, None, &out) {
        Err(e @ DownloadError::Denied { status: 401, .. }) => assert!(e.to_string().contains("API key"), "{e}"),
        other => panic!("{other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_cdn_fetch_never_shows_the_signed_link() {
    let mock = start_mock();
    let dir = temp_dir();
    let cred = Credential::ApiKey { key: "good-key".into(), source: auth::KeySource::Env };
    match place::download(&mock.endpoints(), &cred, 77, None, &dir.join("x.rbxl")) {
        Err(e @ DownloadError::Failed(_)) => {
            let m = e.to_string();
            assert!(m.contains("CDN") && m.contains("404") && !m.contains("SIGNED-SECRET") && !m.contains("good-key"), "{m}");
        }
        other => panic!("{other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn download_resolves_the_sign_in_and_refreshes_it_first() {
    let mock = start_mock();
    mock.state.lock().unwrap().live_refresh = Some("rt0".into());
    let store = MemStore::default();
    store.save(&signed_in(auth::now(), "rt0")).unwrap();
    let a = Auth { ep: mock.endpoints(), store: &store, secret: None };
    fn env_key(k: &str) -> Option<String> {
        (k == "ROBLOX_API_KEY").then(|| "good-key".to_string())
    }
    fn none() -> Option<String> {
        None
    }
    let keys = auth::KeyLookup { env: &env_key, dotenv: None, credential: &none };
    let cred = auth::resolve(&a, &keys, &|_| {}).unwrap();
    match &cred {
        Credential::OAuth(t) => assert_eq!(t.access_token, "at1"),
        _ => panic!("the sign-in comes before the key"),
    }
    let dir = temp_dir();
    place::download(&mock.endpoints(), &cred, 1, None, &dir.join("a.rbxl")).unwrap();

    // sign-in can't be renewed: falls back to the key, with a warning
    store.save(&signed_in(auth::now(), "spent")).unwrap();
    let warned = Mutex::new(String::new());
    let cred = auth::resolve(&a, &keys, &|m| *warned.lock().unwrap() = m.to_string()).unwrap();
    assert_eq!(cred.kind(), "apiKey");
    assert!(warned.lock().unwrap().contains("gate login"));
    let _ = std::fs::remove_dir_all(&dir);
}

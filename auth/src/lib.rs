//! gate's stored Roblox sign-in, shared by gate and gate-view: where the tokens are kept, how
//! they are renewed, and the API key fallback. Signing in itself (`gate login`) is gate's.
//!
//! - [`Auth::access_token`] hands out a fresh access token, refreshing it when it is close to
//!   expiry. Refresh tokens rotate (each one works once), so every refresh stores the new one
//!   before anything else, under a lock file so two programs never spend the same one.
//! - **A refused refresh deletes the stored sign-in**, and a refresh without the client secret
//!   the app needs is refused. So make an `Auth` with [`Auth::stored`], which looks the secret
//!   up where gate keeps it; fill the struct in by hand only in tests.
//! - [`resolve`] picks what a download uses: the signed-in user first, else an API key.
//!
//! Tokens and keys are never printed or logged: [`Tokens`] has a redacting `Debug`.

use base64::Engine;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Service name for the OS credential store (Windows Credential Manager, macOS Keychain).
pub const KEYRING_SERVICE: &str = "gate";

/// The generic credential an API key may be kept in (Windows Credential Manager).
pub const KEY_CREDENTIAL: &str = "gate-opencloud";

/// Refresh the access token when it has less than this left.
const REFRESH_MARGIN: u64 = 60;

/// Roblox refresh tokens last 90 days from when they were issued.
pub const REFRESH_LIFETIME: u64 = 90 * 24 * 3600;

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// Endpoints and the app

/// Roblox's API hosts. Tests point these at a mock server.
#[derive(Clone, Debug)]
pub struct Endpoints {
    /// OAuth base, `https://apis.roblox.com/oauth`.
    pub oauth: String,
    /// Open Cloud base, `https://apis.roblox.com`.
    pub apis: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints { oauth: "https://apis.roblox.com/oauth".into(), apis: "https://apis.roblox.com".into() }
    }
}

impl Endpoints {
    pub fn authorize(&self) -> String {
        format!("{}/v1/authorize", self.oauth)
    }
    pub fn token(&self) -> String {
        format!("{}/v1/token", self.oauth)
    }
    pub fn revoke(&self) -> String {
        format!("{}/v1/token/revoke", self.oauth)
    }
    pub fn userinfo(&self) -> String {
        format!("{}/v1/userinfo", self.oauth)
    }
}

/// The OAuth app gate signs in as. `secret` stays `None` for the public client; it exists only
/// in case Roblox turns out to require one for refresh (`GATE_OAUTH_CLIENT_SECRET`).
#[derive(Clone)]
pub struct Client {
    pub id: String,
    pub secret: Option<String>,
}

/// `~/.gate/config`, then `~/.gate/.env` (where `ROBLOX_API_KEY` lives too), for the OAuth app's
/// settings: a key set in `config` beats the same key in `.env`. `None` when neither exists.
pub fn config_text(dir: &Path) -> Option<String> {
    // the last match wins, so `config` goes last
    let parts: Vec<String> = [".env", "config"].iter().filter_map(|f| std::fs::read_to_string(dir.join(f)).ok()).collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Optional client secret: env `GATE_OAUTH_CLIENT_SECRET`, else [`config_text`].
pub fn client_secret(env: &dyn Fn(&str) -> Option<String>, config: Option<&str>) -> Option<String> {
    env("GATE_OAUTH_CLIENT_SECRET")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| config.and_then(|c| parse_dotenv(c, "GATE_OAUTH_CLIENT_SECRET")))
}

/// The client secret for the sign-in kept in `dir` (`~/.gate`), if the app has one.
pub fn stored_secret(dir: &Path, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    client_secret(env, config_text(dir).as_deref())
}

/// `~/.gate`.
pub fn gate_dir() -> Option<PathBuf> {
    let home = if cfg!(windows) { std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) } else { std::env::var_os("HOME") };
    home.map(|h| PathBuf::from(h).join(".gate"))
}

// ---------------------------------------------------------------------------------------------
// Random names

/// `n` random bytes as base64url without padding (32 bytes give a 43-char PKCE verifier).
pub fn random_token(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::getrandom(&mut b).expect("the OS random number generator failed");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&b)
}


// ---------------------------------------------------------------------------------------------
// .env files

/// The value of `key` in `.env`-style text: `KEY=value`, `export KEY=value`, optional quotes,
/// `#` comments, CRLF. The last line wins, as in a shell.
pub fn parse_dotenv(text: &str, key: &str) -> Option<String> {
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim_start).unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else { continue };
        if k.trim() != key {
            continue;
        }
        let v = v.trim();
        let v = if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) {
            &v[1..v.len() - 1]
        } else {
            // an unquoted value ends at " #"
            v.split(" #").next().unwrap_or(v).trim_end()
        };
        found = Some(v.to_string()).filter(|v| !v.is_empty());
    }
    found
}

// ---------------------------------------------------------------------------------------------
// Tokens and where they are kept

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Unix seconds when the access token stops working.
    pub expires_at: u64,
    /// Unix seconds when the refresh token was issued (it lasts 90 days).
    pub refreshed_at: u64,
    pub scope: String,
    /// The app that issued these; refreshes and revokes go to it.
    pub client_id: String,
    pub user_id: Option<String>,
    pub user_name: Option<String>,
    pub display_name: Option<String>,
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "<redacted>"))
            .field("expires_at", &self.expires_at)
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

/// Where tokens live. The real one is `SystemStore`; tests use `MemStore` or `FileStore`.
pub trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<Tokens>, String>;
    /// Replaces what is stored, all at once: a reader sees the old tokens or the new ones.
    fn save(&self, t: &Tokens) -> Result<(), String>;
    fn delete(&self) -> Result<(), String>;
    /// Where the tokens are (or would be), for `whoami`.
    fn location(&self) -> String;
    /// A lock file serializing refreshes across processes, if the store is shared.
    fn lock_path(&self) -> Option<PathBuf> {
        None
    }
}

#[derive(Default)]
pub struct MemStore(pub Mutex<Option<Tokens>>);

impl TokenStore for MemStore {
    fn load(&self) -> Result<Option<Tokens>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, t: &Tokens) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(t.clone());
        Ok(())
    }
    fn delete(&self) -> Result<(), String> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
    fn location(&self) -> String {
        "memory".into()
    }
}

/// Tokens as JSON in a file (`~/.gate/token.json`), written to a temp file and renamed over.
/// On Unix the file is 0600; on Windows the user profile is already private to the user.
pub struct FileStore {
    pub path: PathBuf,
}

impl TokenStore for FileStore {
    fn load(&self) -> Result<Option<Tokens>, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(s) => serde_json::from_str(&s).map(Some).map_err(|e| format!("{} is damaged ({e}); delete it and run gate login", self.path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("read {}: {e}", self.path.display())),
        }
    }
    fn save(&self, t: &Tokens) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        }
        let tmp = self.path.with_extension(format!("tmp{}", std::process::id()));
        write_private(&tmp, serde_json::to_string(t).unwrap().as_bytes())?;
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("write {}: {e}", self.path.display())
        })
    }
    fn delete(&self) -> Result<(), String> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("delete {}: {e}", self.path.display())),
        }
    }
    fn location(&self) -> String {
        self.path.display().to_string()
    }
    fn lock_path(&self) -> Option<PathBuf> {
        Some(self.path.with_extension("lock"))
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(path).map_err(|e| format!("write {}: {e}", path.display()))?;
    f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| format!("write {}: {e}", path.display()))
}

/// The OS credential store (Windows Credential Manager, macOS Keychain) under service `gate`.
///
/// Windows caps a credential at 2560 bytes (1280 UTF-16 chars) and Roblox tokens are long, so
/// the JSON is split into chunk entries named by a generation (`oauth.<gen>.<i>`). The head
/// entry `oauth` names the generation and chunk count and is written last, in one call, so a
/// reader sees the old tokens or the new ones, never a mix. Old chunks are deleted afterwards.
pub struct KeyringStore {
    pub service: String,
}

/// UTF-16 units per chunk entry: 2000 bytes as Windows stores it, under the 2560-byte cap.
const CHUNK: usize = 1000;

/// Splits `s` into pieces of at most `units` UTF-16 units, never inside a character (a byte
/// split would corrupt a non-ASCII name).
fn chunk_utf16(s: &str, units: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut n) = (0, 0);
    for (i, c) in s.char_indices() {
        if n + c.len_utf16() > units {
            out.push(&s[start..i]);
            start = i;
            n = 0;
        }
        n += c.len_utf16();
    }
    if start < s.len() || out.is_empty() {
        out.push(&s[start..]);
    }
    out
}

#[derive(Serialize, Deserialize)]
struct Head {
    gen: String,
    n: usize,
}

impl KeyringStore {
    fn entry(&self, user: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(&self.service, user).map_err(|e| format!("credential store: {e}"))
    }
    fn head(&self) -> Result<Option<Head>, String> {
        match self.entry("oauth")?.get_password() {
            Ok(s) => serde_json::from_str(&s).map(Some).map_err(|e| format!("credential store entry gate/oauth is damaged ({e}); run gate logout, then gate login")),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("credential store: {e}")),
        }
    }
    fn delete_chunks(&self, h: &Head) {
        for i in 0..h.n {
            if let Ok(e) = self.entry(&format!("oauth.{}.{i}", h.gen)) {
                let _ = e.delete_credential();
            }
        }
    }
}

impl TokenStore for KeyringStore {
    fn load(&self) -> Result<Option<Tokens>, String> {
        // a save in another gate may replace the head and delete the old chunks between our
        // reads: read the head again and retry once before calling it damaged
        let mut tries = 0;
        loop {
            let Some(h) = self.head()? else { return Ok(None) };
            let mut s = String::new();
            let mut missing = None;
            for i in 0..h.n {
                match self.entry(&format!("oauth.{}.{i}", h.gen))?.get_password() {
                    Ok(p) => s += &p,
                    Err(e) => {
                        missing = Some(format!("credential store: part {i} of the gate sign-in is missing ({e}); run gate login"));
                        break;
                    }
                }
            }
            match missing {
                Some(_) if tries == 0 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(50));
                }
                Some(e) => return Err(e),
                None => {
                    return serde_json::from_str(&s).map(Some).map_err(|e| format!("credential store: the gate sign-in is damaged ({e}); run gate login"))
                }
            }
        }
    }
    fn save(&self, t: &Tokens) -> Result<(), String> {
        let old = self.head().ok().flatten();
        let json = serde_json::to_string(t).unwrap();
        let gen = random_token(6);
        let chunks = chunk_utf16(&json, CHUNK);
        for (i, c) in chunks.iter().enumerate() {
            self.entry(&format!("oauth.{gen}.{i}"))?.set_password(c).map_err(|e| format!("credential store: {e}"))?;
        }
        let head = serde_json::to_string(&Head { gen, n: chunks.len() }).unwrap();
        self.entry("oauth")?.set_password(&head).map_err(|e| format!("credential store: {e}"))?;
        if let Some(h) = old {
            self.delete_chunks(&h);
        }
        Ok(())
    }
    fn delete(&self) -> Result<(), String> {
        if let Some(h) = self.head()? {
            let _ = self.entry("oauth")?.delete_credential();
            self.delete_chunks(&h);
        }
        Ok(())
    }
    fn location(&self) -> String {
        if cfg!(windows) {
            "Windows Credential Manager".into()
        } else if cfg!(target_os = "macos") {
            "macOS Keychain".into()
        } else {
            "credential store".into()
        }
    }
}

/// The real store: the OS credential store, falling back to `~/.gate/token.json` when that
/// fails. Saving to one removes the other copy, so only one is ever current.
pub struct SystemStore {
    pub keyring: KeyringStore,
    pub file: FileStore,
}

impl SystemStore {
    pub fn new(dir: &Path) -> SystemStore {
        SystemStore { keyring: KeyringStore { service: KEYRING_SERVICE.into() }, file: FileStore { path: dir.join("token.json") } }
    }
}

impl TokenStore for SystemStore {
    fn load(&self) -> Result<Option<Tokens>, String> {
        match self.keyring.load() {
            Ok(Some(t)) => Ok(Some(t)),
            Ok(None) | Err(_) => self.file.load(),
        }
    }
    fn save(&self, t: &Tokens) -> Result<(), String> {
        match self.keyring.save(t) {
            Ok(()) => {
                let _ = self.file.delete();
                Ok(())
            }
            Err(ke) => {
                self.file.save(t).map_err(|fe| format!("{ke}; and the fallback file: {fe}"))?;
                let _ = self.keyring.delete();
                Ok(())
            }
        }
    }
    fn delete(&self) -> Result<(), String> {
        let a = self.keyring.delete();
        let b = self.file.delete();
        a.and(b)
    }
    fn location(&self) -> String {
        if self.file.path.exists() && !matches!(self.keyring.load(), Ok(Some(_))) {
            self.file.location()
        } else {
            self.keyring.location()
        }
    }
    fn lock_path(&self) -> Option<PathBuf> {
        self.file.lock_path()
    }
}

// ---------------------------------------------------------------------------------------------
// Talking to the token endpoint

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    scope: Option<String>,
}

/// An OAuth endpoint said no. `status` 0 means it couldn't be reached.
#[derive(Debug)]
pub struct OAuthError {
    pub status: u16,
    pub error: String,
    pub description: String,
}

impl std::fmt::Display for OAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.status == 0 {
            write!(f, "can't reach Roblox: {}", self.description)
        } else if self.description.is_empty() {
            write!(f, "Roblox answered {} {}", self.status, self.error)
        } else {
            write!(f, "Roblox answered {} {}: {}", self.status, self.error, self.description)
        }
    }
}

/// The agent for calls to Roblox. It follows no redirect.
pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(15)).timeout(Duration::from_secs(120)).redirects(0).build()
}

/// For token calls: a refresh must finish well inside the 30 s after which another gate treats
/// the refresh lock as stale, or both would spend the same single-use refresh token.
fn token_agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout(Duration::from_secs(20)).redirects(0).build()
}

fn oauth_error(e: ureq::Error) -> OAuthError {
    match e {
        ureq::Error::Status(status, resp) => {
            let body: serde_json::Value = resp.into_json().unwrap_or_default();
            let error = body["error"].as_str().or(body["message"].as_str()).unwrap_or("").to_string();
            let description = body["error_description"].as_str().unwrap_or("").to_string();
            OAuthError { status, error: clip(&error), description: clip(&description) }
        }
        e => OAuthError { status: 0, error: String::new(), description: e.to_string() },
    }
}

/// Text from a server, safe and short enough for a message.
pub fn clip(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).take(300).collect();
    s
}

fn token_call(ep: &Endpoints, client: &Client, form: &[(&str, &str)]) -> Result<TokenResponse, OAuthError> {
    let mut f: Vec<(&str, &str)> = form.to_vec();
    f.push(("client_id", &client.id));
    if let Some(s) = &client.secret {
        f.push(("client_secret", s));
    }
    let resp = token_agent().post(&ep.token()).send_form(&f).map_err(oauth_error)?;
    resp.into_json().map_err(|e| OAuthError { status: 200, error: "bad response".into(), description: e.to_string() })
}

/// Swaps the browser sign-in's code for tokens. Nothing is stored yet.
pub fn exchange_code(ep: &Endpoints, client: &Client, code: &str, verifier: &str) -> Result<Tokens, OAuthError> {
    let r = token_call(ep, client, &[("grant_type", "authorization_code"), ("code", code), ("code_verifier", verifier)])?;
    Ok(tokens_from(r, &client.id, None))
}

fn tokens_from(r: TokenResponse, client_id: &str, prev: Option<&Tokens>) -> Tokens {
    let t = now();
    Tokens {
        access_token: r.access_token,
        // a refresh that returns no new refresh token keeps the old one
        refresh_token: r.refresh_token.or_else(|| prev.and_then(|p| p.refresh_token.clone())),
        expires_at: t + r.expires_in.unwrap_or(899),
        refreshed_at: t,
        scope: r.scope.or_else(|| prev.map(|p| p.scope.clone())).unwrap_or_default(),
        client_id: client_id.to_string(),
        user_id: prev.and_then(|p| p.user_id.clone()),
        user_name: prev.and_then(|p| p.user_name.clone()),
        display_name: prev.and_then(|p| p.display_name.clone()),
    }
}

/// Fills in who signed in from `/v1/userinfo`. Best effort: a failure leaves the fields empty.
pub fn fill_user(ep: &Endpoints, t: &mut Tokens) {
    let Ok(resp) = agent().get(&ep.userinfo()).set("Authorization", &format!("Bearer {}", t.access_token)).call() else { return };
    let Ok(v) = resp.into_json::<serde_json::Value>() else { return };
    let s = |k: &str| v[k].as_str().map(str::to_string).or_else(|| v[k].as_u64().map(|n| n.to_string()));
    t.user_id = s("sub");
    t.user_name = s("preferred_username").or_else(|| s("name"));
    t.display_name = s("nickname");
}

// ---------------------------------------------------------------------------------------------
// Using the stored sign-in

/// The signed-in user's tokens, refreshed when needed.
pub struct Auth<'a> {
    pub ep: Endpoints,
    pub store: &'a dyn TokenStore,
    /// Used for refresh and revoke when set (`GATE_OAUTH_CLIENT_SECRET`).
    pub secret: Option<String>,
}

/// Why there is no access token.
#[derive(Debug)]
pub enum TokenError {
    /// The refresh token was refused: the user has to sign in again. Stored tokens are gone.
    Expired(String),
    /// Anything else (store, network); the stored sign-in is kept.
    Other(String),
}

impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenError::Expired(s) | TokenError::Other(s) => f.write_str(s),
        }
    }
}

/// Holds `<store>.lock` while a refresh spends the refresh token.
struct LockGuard(Option<PathBuf>);

impl Drop for LockGuard {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn take_lock(path: Option<PathBuf>) -> Result<LockGuard, String> {
    let Some(p) = path else { return Ok(LockGuard(None)) };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let start = Instant::now();
    loop {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(_) => return Ok(LockGuard(Some(p))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // a crashed gate leaves the lock: a refresh never takes 30 s
                let stale = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age > Duration::from_secs(30));
                if stale {
                    let _ = std::fs::remove_file(&p);
                    continue;
                }
                if start.elapsed() > Duration::from_secs(40) {
                    return Err(format!("another gate is refreshing the sign-in ({} is held). Try again, or delete it if no gate is running", p.display()));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(format!("lock {}: {e}", p.display())),
        }
    }
}

impl<'a> Auth<'a> {
    /// For the sign-in kept in `dir` (`~/.gate`), with the client secret gate uses for it.
    pub fn stored(ep: Endpoints, store: &'a dyn TokenStore, dir: &Path, env: &dyn Fn(&str) -> Option<String>) -> Auth<'a> {
        Auth { ep, store, secret: stored_secret(dir, env) }
    }
}

impl Auth<'_> {
    /// `None` when nobody is signed in. Refreshes when under a minute is left.
    pub fn access_token(&self) -> Result<Option<Tokens>, TokenError> {
        let Some(t) = self.store.load().map_err(TokenError::Other)? else { return Ok(None) };
        if t.expires_at > now() + REFRESH_MARGIN {
            return Ok(Some(t));
        }
        self.refresh().map(Some)
    }

    /// Spends the refresh token for new tokens and stores them before returning.
    pub fn refresh(&self) -> Result<Tokens, TokenError> {
        let _lock = take_lock(self.store.lock_path()).map_err(TokenError::Other)?;
        // another gate may have refreshed while we waited for the lock
        let Some(t) = self.store.load().map_err(TokenError::Other)? else {
            return Err(TokenError::Expired("you were signed out while gate waited. Run gate login".into()));
        };
        if t.expires_at > now() + REFRESH_MARGIN {
            return Ok(t);
        }
        let Some(rt) = t.refresh_token.clone() else {
            let _ = self.store.delete();
            return Err(TokenError::Expired("the gate sign-in expired and Roblox gave no refresh token. Run gate login".into()));
        };
        let client = Client { id: t.client_id.clone(), secret: self.secret.clone() };
        match token_call(&self.ep, &client, &[("grant_type", "refresh_token"), ("refresh_token", &rt)]) {
            Ok(r) => {
                let new = tokens_from(r, &t.client_id, Some(&t));
                // the old refresh token is spent: store the new one before anything else
                self.store.save(&new).map_err(|e| {
                    TokenError::Other(format!("refreshed the sign-in but couldn't store the new tokens ({e}); the old ones no longer work. Run gate login"))
                })?;
                Ok(new)
            }
            Err(e) if (400..500).contains(&e.status) && e.status != 429 => {
                let _ = self.store.delete();
                Err(TokenError::Expired(format!("the gate sign-in can't be renewed ({e}). Run gate login")))
            }
            Err(e) => Err(TokenError::Other(format!("couldn't renew the gate sign-in: {e}. Try again"))),
        }
    }

    /// Revokes the refresh token (best effort) and deletes the stored tokens. Returns whether
    /// anyone was signed in and the revoke result (`None` when there was nothing to revoke).
    pub fn logout(&self) -> Result<(bool, Option<Result<(), String>>), String> {
        let t = self.store.load().unwrap_or(None);
        let revoked = t.as_ref().and_then(|t| t.refresh_token.as_ref().map(|rt| (t, rt))).map(|(t, rt)| {
            let mut f: Vec<(&str, &str)> = vec![("token", rt), ("client_id", &t.client_id)];
            if let Some(s) = &self.secret {
                f.push(("client_secret", s));
            }
            token_agent().post(&self.ep.revoke()).send_form(&f).map(|_| ()).map_err(|e| oauth_error(e).to_string())
        });
        self.store.delete()?;
        Ok((t.is_some(), revoked))
    }
}

// ---------------------------------------------------------------------------------------------
// API keys and choosing a credential

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeySource {
    /// `ROBLOX_API_KEY` in the environment.
    Env,
    /// `ROBLOX_API_KEY=` in this file (`~/.gate/.env`).
    DotEnv(PathBuf),
    /// The `gate-opencloud` generic credential.
    CredentialManager,
}

impl KeySource {
    pub fn describe(&self) -> String {
        match self {
            KeySource::Env => "ROBLOX_API_KEY environment variable".into(),
            KeySource::DotEnv(p) => format!("ROBLOX_API_KEY in {}", p.display()),
            KeySource::CredentialManager => format!("credential {KEY_CREDENTIAL}"),
        }
    }
    pub fn tag(&self) -> &'static str {
        match self {
            KeySource::Env => "env",
            KeySource::DotEnv(_) => "dotenv",
            KeySource::CredentialManager => "credentialManager",
        }
    }
}

/// Where API keys are looked for, injectable for tests.
pub struct KeyLookup<'a> {
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub dotenv: Option<PathBuf>,
    pub credential: &'a dyn Fn() -> Option<String>,
}

/// An API key: env `ROBLOX_API_KEY`, else `ROBLOX_API_KEY=` in `~/.gate/.env`, else the
/// `gate-opencloud` credential.
pub fn find_api_key(l: &KeyLookup) -> Option<(String, KeySource)> {
    if let Some(k) = (l.env)("ROBLOX_API_KEY").map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
        return Some((k, KeySource::Env));
    }
    if let Some(p) = &l.dotenv {
        if let Some(k) = std::fs::read_to_string(p).ok().and_then(|s| parse_dotenv(&s, "ROBLOX_API_KEY")) {
            return Some((k, KeySource::DotEnv(p.clone())));
        }
    }
    (l.credential)().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).map(|k| (k, KeySource::CredentialManager))
}

fn key_credential_entry() -> Option<keyring::Entry> {
    if cfg!(windows) {
        keyring::Entry::new_with_target(KEY_CREDENTIAL, KEY_CREDENTIAL, "ROBLOX_API_KEY")
    } else {
        keyring::Entry::new(KEY_CREDENTIAL, "ROBLOX_API_KEY")
    }
    .ok()
}

/// Reads the `gate-opencloud` generic credential. Its blob may be UTF-16 (cmdkey, the Credential
/// Manager window, keyring) or UTF-8 (other tools).
pub fn read_key_credential() -> Option<String> {
    let entry = key_credential_entry()?;
    decode_secret(&entry.get_secret().ok()?)
}

/// Whether a credential store entry exists, asked for its attributes only: on Windows that
/// never decodes the secret (keyring's macOS store reads it to answer and drops it). For
/// `gate doctor`, which reports presence and never a value.
fn entry_present(e: &keyring::Entry) -> Result<bool, String> {
    // macOS: keyring's get_attributes reads the secret itself, and a new gate binary then gets
    // the keychain's "Allow gate to use..." prompt, which blocks until someone clicks. A
    // presence check must never prompt, so on macOS it doesn't ask at all.
    if cfg!(target_os = "macos") {
        let _ = e;
        return Err(MAC_KEYCHAIN_UNASKED.into());
    }
    presence(e.get_attributes())
}

/// Why a presence check didn't ask the macOS keychain (see [`entry_present`]).
pub const MAC_KEYCHAIN_UNASKED: &str = "not asked: on macOS reading the keychain can raise a permission prompt (gate whoami checks the sign-in)";

/// A credential store answer as presence: no entry is `false`, any other error stays one. Pure.
fn presence<T>(answer: Result<T, keyring::Error>) -> Result<bool, String> {
    match answer {
        Ok(_) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(e) => Err(format!("credential store: {e}")),
    }
}

/// Whether the `gate-opencloud` credential exists, without reading the key ([`entry_present`]).
pub fn key_credential_present() -> Result<bool, String> {
    key_present(key_credential_entry().map(|e| entry_present(&e)))
}

/// The store's answer for `gate-opencloud`, or `false` when no entry could even be named. Pure.
fn key_present(asked: Option<Result<bool, String>>) -> Result<bool, String> {
    asked.unwrap_or(Ok(false))
}

/// Where a gate sign-in is stored (`dir` is `~/.gate`), if one is: the credential store's head
/// entry `oauth`, else `token.json`. Presence only: no token is read and none is refreshed, so
/// it says nothing about whether the sign-in still works (`gate whoami` does).
pub fn sign_in_present(dir: &Path) -> Result<Option<String>, String> {
    let store = SystemStore::new(dir);
    let keyring = store.keyring.entry("oauth").and_then(|e| entry_present(&e));
    sign_in_where(keyring, store.keyring.location(), store.file.path.is_file().then(|| store.file.location()))
}

/// Where the sign-in is, from the store's answer for `oauth` and `token_file` (the file's
/// location when it exists): the store first, then the file; the store's error only when there
/// is no file either. Pure.
fn sign_in_where(keyring: Result<bool, String>, keyring_location: String, token_file: Option<String>) -> Result<Option<String>, String> {
    if let Ok(true) = keyring {
        return Ok(Some(keyring_location));
    }
    if let Some(f) = token_file {
        return Ok(Some(f));
    }
    keyring.map(|_| None)
}

pub fn decode_secret(b: &[u8]) -> Option<String> {
    let utf16 = b.len() >= 2 && b.len().is_multiple_of(2) && b.iter().skip(1).step_by(2).all(|&x| x == 0);
    let s = if utf16 {
        let w: Vec<u16> = b.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16(&w).ok()?
    } else {
        String::from_utf8(b.to_vec()).ok()?
    };
    Some(s.trim().to_string()).filter(|s| !s.is_empty())
}

/// What a request to Open Cloud authenticates with.
pub enum Credential {
    OAuth(Tokens),
    ApiKey { key: String, source: KeySource },
}

impl Credential {
    /// The header to send. Values never go anywhere else.
    pub fn header(&self) -> (&'static str, String) {
        match self {
            Credential::OAuth(t) => ("Authorization", format!("Bearer {}", t.access_token)),
            Credential::ApiKey { key, .. } => ("x-api-key", key.clone()),
        }
    }
    pub fn kind(&self) -> &'static str {
        match self {
            Credential::OAuth(_) => "oauth",
            Credential::ApiKey { .. } => "apiKey",
        }
    }
    pub fn describe(&self) -> String {
        match self {
            Credential::OAuth(t) => format!("signed in as {}", t.user_name.as_deref().or(t.user_id.as_deref()).unwrap_or("a Roblox user")),
            Credential::ApiKey { source, .. } => format!("API key from {}", source.describe()),
        }
    }
}

pub const NO_CREDENTIAL: &str = "gate isn't signed in to Roblox and has no API key. Run gate login (signs in with Roblox in the browser), \
or set ROBLOX_API_KEY (a user API key with Legacy Assets legacy-asset:manage, plus asset:read), or put ROBLOX_API_KEY=<key> in ~/.gate/.env";

/// The signed-in user first, else an API key. A sign-in that can't be renewed falls back to a
/// key when there is one (`warn` says so).
pub fn resolve(auth: &Auth, keys: &KeyLookup, warn: &dyn Fn(&str)) -> Result<Credential, String> {
    let oauth_err = match auth.access_token() {
        Ok(Some(t)) => return Ok(Credential::OAuth(t)),
        Ok(None) => None,
        Err(e) => Some(e.to_string()),
    };
    match (find_api_key(keys), oauth_err) {
        (Some((key, source)), err) => {
            if let Some(e) = err {
                warn(&format!("{e}. Using the API key from {} meanwhile", source.describe()));
            }
            Ok(Credential::ApiKey { key, source })
        }
        (None, Some(e)) => Err(e),
        (None, None) => Err(NO_CREDENTIAL.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(expires_at: u64) -> Tokens {
        Tokens {
            access_token: "at".into(),
            refresh_token: Some("rt".into()),
            expires_at,
            refreshed_at: now(),
            scope: "openid".into(),
            client_id: "c".into(),
            user_id: Some("1".into()),
            user_name: Some("u".into()),
            display_name: None,
        }
    }

    #[test]
    fn sign_in_present_prefers_the_store_then_token_json_and_keeps_a_store_error_only_without_one() {
        let (store, file) = ("store".to_string(), Some("token.json".to_string()));
        let err = || Err::<bool, String>("credential store: locked".into());
        assert_eq!(sign_in_where(Ok(true), store.clone(), file.clone()), Ok(Some(store.clone())));
        assert_eq!(sign_in_where(Ok(true), store.clone(), None), Ok(Some(store.clone())));
        assert_eq!(sign_in_where(Ok(false), store.clone(), file.clone()), Ok(file.clone()));
        assert_eq!(sign_in_where(err(), store.clone(), file.clone()), Ok(file.clone()));
        assert_eq!(sign_in_where(err(), store.clone(), None), Err("credential store: locked".into()));
        assert_eq!(sign_in_where(Ok(false), store, None), Ok(None));
    }

    #[test]
    fn credential_presence_maps_no_entry_to_false_and_keeps_other_errors() {
        assert_eq!(presence(Ok(())), Ok(true));
        assert_eq!(presence::<()>(Err(keyring::Error::NoEntry)), Ok(false));
        assert!(presence::<()>(Err(keyring::Error::Invalid("target".into(), "bad".into()))).is_err());
        assert_eq!(key_present(None), Ok(false));
        assert_eq!(key_present(Some(Ok(true))), Ok(true));
        assert_eq!(key_present(Some(Err("x".into()))), Err("x".into()));
    }

    #[test]
    fn dotenv_parsing() {
        let text = "# keys\r\nOTHER=1\r\nexport ROBLOX_API_KEY = \"abc def\"\r\n";
        assert_eq!(parse_dotenv(text, "ROBLOX_API_KEY"), Some("abc def".into()));
        assert_eq!(parse_dotenv("ROBLOX_API_KEY=k1 # old\nROBLOX_API_KEY='k2'\n", "ROBLOX_API_KEY"), Some("k2".into()));
        assert_eq!(parse_dotenv("ROBLOX_API_KEY=\n", "ROBLOX_API_KEY"), None);
        assert_eq!(parse_dotenv("ROBLOX_API_KEYX=1\n#ROBLOX_API_KEY=2", "ROBLOX_API_KEY"), None);
        assert_eq!(parse_dotenv("ROBLOX_API_KEY=a=b==", "ROBLOX_API_KEY"), Some("a=b==".into()));
    }

    #[test]
    fn resolve_order() {
        let dir = std::env::temp_dir().join(format!("gate-auth-unit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dotenv = dir.join(".env");
        std::fs::write(&dotenv, "ROBLOX_API_KEY=file-key\n").unwrap();
        fn env_key(k: &str) -> Option<String> {
            (k == "ROBLOX_API_KEY").then(|| "env-key".to_string())
        }
        fn env_none(_: &str) -> Option<String> {
            None
        }
        fn cred() -> Option<String> {
            Some("cred-key".to_string())
        }
        fn no_cred() -> Option<String> {
            None
        }
        let warn = |_: &str| {};

        let store = MemStore::default();
        let auth = Auth { ep: Endpoints::default(), store: &store, secret: None };
        let keys = |env: &'static dyn Fn(&str) -> Option<String>, dotenv: Option<PathBuf>, c: &'static dyn Fn() -> Option<String>| KeyLookup { env, dotenv, credential: c };

        // signed in beats every key
        store.save(&tokens(now() + 600)).unwrap();
        let c = resolve(&auth, &keys(&env_key, Some(dotenv.clone()), &cred), &warn).unwrap();
        assert_eq!(c.kind(), "oauth");
        assert_eq!(c.header(), ("Authorization", "Bearer at".to_string()));
        store.delete().unwrap();

        let pick = |k: KeyLookup| match resolve(&auth, &k, &warn) {
            Ok(Credential::ApiKey { key, source }) => Some((key, source)),
            _ => None,
        };
        assert_eq!(pick(keys(&env_key, Some(dotenv.clone()), &cred)), Some(("env-key".into(), KeySource::Env)));
        assert_eq!(pick(keys(&env_none, Some(dotenv.clone()), &cred)), Some(("file-key".into(), KeySource::DotEnv(dotenv.clone()))));
        assert_eq!(pick(keys(&env_none, Some(dir.join("missing")), &cred)), Some(("cred-key".into(), KeySource::CredentialManager)));
        assert!(resolve(&auth, &keys(&env_none, None, &no_cred), &warn).err().unwrap().contains("gate login"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn secret_decoding() {
        let w: Vec<u8> = "key1".encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        assert_eq!(decode_secret(&w), Some("key1".into()));
        assert_eq!(decode_secret(b"key2\n"), Some("key2".into()));
        assert_eq!(decode_secret(b""), None);
    }

    #[test]
    fn file_store_round_trip() {
        let dir = std::env::temp_dir().join(format!("gate-auth-file-{}", std::process::id()));
        let s = FileStore { path: dir.join("token.json") };
        assert_eq!(s.load().unwrap(), None);
        let t = tokens(5);
        s.save(&t).unwrap();
        assert_eq!(s.load().unwrap(), Some(t));
        s.delete().unwrap();
        assert_eq!(s.load().unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chunks_never_split_a_character() {
        let s = format!("{}é\u{1F600}{}", "a".repeat(998), "b".repeat(5));
        let parts = chunk_utf16(&s, 1000);
        assert_eq!(parts.concat(), s);
        assert!(parts.iter().all(|p| p.encode_utf16().count() <= 1000), "{:?}", parts.iter().map(|p| p.len()).collect::<Vec<_>>());
        assert_eq!(parts[0], format!("{}é", "a".repeat(998)));
        assert_eq!(chunk_utf16("", 10), vec![""]);
        assert_eq!(chunk_utf16("abcd", 2), vec!["ab", "cd"]);
    }

    #[test]
    fn debug_redacts() {
        let d = format!("{:?}", tokens(1));
        assert!(!d.contains("\"at\"") && !d.contains("\"rt\""), "{d}");
    }

    /// A token endpoint on 127.0.0.1 that answers `n` refreshes with `status` and gives back
    /// the forms it was sent.
    fn token_endpoint(n: usize, status: u16) -> (Endpoints, std::thread::JoinHandle<Vec<String>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let h = std::thread::spawn(move || {
            (0..n)
                .map(|_| {
                    let mut req = server.recv().unwrap();
                    let mut form = String::new();
                    req.as_reader().read_to_string(&mut form).unwrap();
                    let body = if status == 200 { r#"{"access_token":"at2","refresh_token":"rt2","expires_in":900}"# } else { r#"{"error":"invalid_client"}"# };
                    req.respond(tiny_http::Response::from_string(body).with_status_code(status)).unwrap();
                    form
                })
                .collect()
        });
        (Endpoints { oauth: url.clone(), apis: url }, h)
    }

    /// Every place gate looks for the client secret, through the constructor every program
    /// uses: a refresh without it is refused, which signs the person out.
    #[test]
    fn stored_sign_in_refreshes_with_the_secret_gate_keeps() {
        let dir = std::env::temp_dir().join(format!("gate-auth-secret-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = FileStore { path: dir.join("token.json") };
        let none = |_: &str| None;
        let env = |k: &str| (k == "GATE_OAUTH_CLIENT_SECRET").then(|| "from-env".to_string());
        let (ep, seen) = token_endpoint(4, 200);
        let refresh = |env: &dyn Fn(&str) -> Option<String>| {
            store.save(&tokens(now())).unwrap();
            let t = Auth::stored(ep.clone(), &store, &dir, env).access_token().unwrap().unwrap();
            assert_eq!((t.access_token.as_str(), t.refresh_token.as_deref()), ("at2", Some("rt2")));
            assert_eq!(store.load().unwrap(), Some(t));
        };
        refresh(&none);
        std::fs::write(dir.join(".env"), "ROBLOX_API_KEY=x\nGATE_OAUTH_CLIENT_SECRET=from-dotenv\n").unwrap();
        refresh(&none);
        std::fs::write(dir.join("config"), "GATE_OAUTH_CLIENT_SECRET=from-config\n").unwrap();
        refresh(&none);
        refresh(&env);
        let seen = seen.join().unwrap();
        let secret = |f: &String| f.split('&').find_map(|p| p.strip_prefix("client_secret=").map(str::to_string));
        assert_eq!(seen.iter().map(secret).collect::<Vec<_>>(), [None, Some("from-dotenv".into()), Some("from-config".into()), Some("from-env".into())]);
        assert!(!dir.join("token.lock").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_refusal_drops_the_sign_in() {
        for (status, kept) in [(500, true), (429, true), (401, false)] {
            let (ep, seen) = token_endpoint(1, status);
            let store = MemStore(Mutex::new(Some(tokens(now()))));
            let dir = std::env::temp_dir().join(format!("gate-auth-none-{}", std::process::id()));
            assert!(Auth::stored(ep, &store, &dir, &|_| None).access_token().is_err());
            assert_eq!(store.load().unwrap().is_some(), kept, "{status}");
            seen.join().unwrap();
        }
    }
}

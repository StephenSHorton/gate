//! Downloading a place file from Roblox (Open Cloud asset delivery), as the signed-in user or
//! with an API key.
//!
//! `GET /asset-delivery-api/v1/assetId/{placeId}[/version/{n}]` answers with a short-lived CDN
//! `location`; the file comes from there with no credential attached. A place id is also its
//! asset id. What downloads is the latest Team Create save (proven in S1, see
//! docs/design/place-copies.md), not the last publish.

use crate::auth::{agent, clip, Credential, Endpoints};
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};

/// A saved version of a place, from `/assets/v1/assets/{id}/versions`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionInfo {
    pub version: u64,
    pub create_time: Option<String>,
}

#[derive(Debug)]
pub struct Downloaded {
    pub file: PathBuf,
    pub bytes: u64,
    /// `binary` (`<roblox!`) or `xml` (`<roblox `).
    pub format: &'static str,
    /// The newest saved version, when Roblox lists versions for this credential.
    pub latest: Option<VersionInfo>,
}

#[derive(Debug)]
pub enum DownloadError {
    /// Roblox refused this credential for this place (401/403/409): exit 2.
    Denied { status: u16, message: String },
    /// Anything else: exit 1.
    Failed(String),
}

impl DownloadError {
    pub fn exit_code(&self) -> i32 {
        match self {
            DownloadError::Denied { .. } => 2,
            DownloadError::Failed(_) => 1,
        }
    }
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DownloadError::Denied { message, .. } | DownloadError::Failed(message) => f.write_str(message),
        }
    }
}

/// What Roblox said in an error body (`errors[0].message`, `message` or `error`).
fn roblox_message(body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let m = v["errors"][0]["message"].as_str().or(v["message"].as_str()).or(v["error"].as_str()).unwrap_or("");
    clip(m)
}

fn denied_message(status: u16, place: u64, cred: &Credential, said: &str) -> String {
    let said = if said.is_empty() { String::new() } else { format!(" Roblox said: \"{said}\".") };
    let oauth = matches!(cred, Credential::OAuth(_));
    match status {
        401 if oauth => format!("Roblox didn't accept the gate sign-in (401).{said} Run gate login again"),
        401 => format!(
            "Roblox didn't accept the API key (401).{said} It may be expired, deleted, or limited to other IP addresses: check it on the Creator Dashboard (API Keys) or make a new one, or run gate login instead"
        ),
        403 if oauth => format!(
            "the gate sign-in doesn't allow downloading place {place} (403).{said} Run gate login again and, on Roblox's consent page, allow access for the place's owner (you, or the group that owns it)"
        ),
        403 => format!(
            "the API key can't download place {place} (403).{said} It needs Legacy Assets (legacy-asset:manage) for the place's owner, and its IP allowlist must include this computer. Group API keys can't download places: use your own user key, or gate login"
        ),
        _ => format!(
            "Roblox refused place {place} to {} ({status}).{said} They need access to the experience: for a group's place, a role that can edit it (\"Create and edit community experiences\", or legacy Admin). Group API keys can't download places at all: use a user's own key, or gate login",
            if oauth { "the signed-in user" } else { "this API key's owner" }
        ),
    }
}

/// An asset delivery error, from the HTTP status or the body's `errors[0].code`.
fn status_error(status: u16, place: u64, version: Option<u64>, cred: &Credential, what: &str, said: &str) -> DownloadError {
    let tail = if said.is_empty() { String::new() } else { format!(": {said}") };
    match status {
        401 | 403 | 409 => DownloadError::Denied { status, message: denied_message(status, place, cred, said) },
        404 => DownloadError::Failed(format!(
            "{what} doesn't exist (404{tail}). Check the place id (the number in the place's URL){}",
            if version.is_some() { " and the version" } else { "" }
        )),
        429 => DownloadError::Failed("Roblox is rate-limiting downloads (429). Wait a minute and try again".into()),
        0 => DownloadError::Failed(format!("Roblox gave no download location for {what}{tail}. Try again")),
        _ => DownloadError::Failed(format!("Roblox answered {status} for {what}{tail}. Try again")),
    }
}

/// The newest saved version of `place`, or `None` when Roblox doesn't list them for this
/// credential (the key lacks `asset:read`, say). Never fails the download.
pub fn latest_version(ep: &Endpoints, cred: &Credential, place: u64) -> Option<VersionInfo> {
    let (h, v) = cred.header();
    let url = format!("{}/assets/v1/assets/{place}/versions?maxPageSize=1", ep.apis);
    let body: Value = agent().get(&url).set(h, &v).call().ok()?.into_json().ok()?;
    let first = &body["assetVersions"][0];
    let version = first["path"].as_str()?.rsplit('/').next()?.parse().ok()?;
    Some(VersionInfo { version, create_time: first["createTime"].as_str().map(str::to_string) })
}

/// Who owns `place` (a place id is its asset id), from Open Cloud's asset read
/// (`GET /assets/v1/assets/{id}`, scope `asset:read`, which the sign-in has):
/// `creationContext.creator`. `gate world assets` uploads as that owner when the project names
/// none (`world::assets`).
pub fn owner(ep: &Endpoints, cred: &Credential, place: u64) -> Result<crate::world::assets::Creator, String> {
    let (h, v) = cred.header();
    let url = format!("{}/assets/v1/assets/{place}", ep.apis);
    let body: Value = match agent().get(&url).set(h, &v).call() {
        Ok(resp) => resp.into_json().map_err(|e| format!("Roblox's answer for asset {place} wasn't JSON ({e})"))?,
        Err(ureq::Error::Status(status, resp)) => return Err(format!("Roblox answered {status} for asset {place}: {}", roblox_message(&resp.into_string().unwrap_or_default()))),
        Err(e) => return Err(format!("can't reach Roblox: {e}")),
    };
    crate::world::assets::creator_of_asset(&body).ok_or_else(|| format!("Roblox's answer for place {place} names no owner"))
}

/// Downloads `place` (or one saved `version` of it) to `out`.
pub fn download(ep: &Endpoints, cred: &Credential, place: u64, version: Option<u64>, out: &Path) -> Result<Downloaded, DownloadError> {
    let (h, v) = cred.header();
    let url = match version {
        Some(n) => format!("{}/asset-delivery-api/v1/assetId/{place}/version/{n}", ep.apis),
        None => format!("{}/asset-delivery-api/v1/assetId/{place}", ep.apis),
    };
    let what = match version {
        Some(n) => format!("place {place} version {n}"),
        None => format!("place {place}"),
    };
    let location = match agent().get(&url).set(h, &v).set("Accept", "application/json").call() {
        Ok(resp) if (300..400).contains(&resp.status()) => resp.header("Location").map(str::to_string),
        Ok(resp) => {
            let body: Value = resp.into_json().map_err(|e| DownloadError::Failed(format!("Roblox's answer for {what} wasn't JSON ({e}). Try again")))?;
            match body["location"].as_str() {
                Some(l) => Some(l.to_string()),
                None => {
                    // asset delivery answers 200 with `errors[].code` (409 for no access, 404 ...)
                    let said = roblox_message(&body.to_string());
                    let status = body["errors"][0]["code"].as_u64().unwrap_or(0) as u16;
                    return Err(status_error(status, place, version, cred, &what, &said));
                }
            }
        }
        Err(ureq::Error::Status(status, resp)) => {
            let said = roblox_message(&resp.into_string().unwrap_or_default());
            return Err(status_error(status, place, version, cred, &what, &said));
        }
        Err(e) => return Err(DownloadError::Failed(format!("can't reach Roblox: {e}. Check the connection and try again"))),
    };
    let location = location.ok_or_else(|| DownloadError::Failed(format!("Roblox gave no download location for {what}. Try again")))?;

    // The CDN link is pre-signed: no credential goes to it.
    let resp = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .get(&location)
        .call()
        .map_err(|e| DownloadError::Failed(format!("downloading {what} from Roblox's CDN failed: {}. Try again (the link lasts a few minutes)", cdn_error(&e))))?;
    let mut data = Vec::new();
    resp.into_reader().read_to_end(&mut data).map_err(|e| DownloadError::Failed(format!("downloading {what}: {e}. Try again")))?;
    // ureq unpacks Content-Encoding: gzip; a file stored gzipped without the header is unpacked here
    if data.starts_with(&[0x1f, 0x8b]) {
        let mut un = Vec::new();
        flate2::read::GzDecoder::new(&data[..]).read_to_end(&mut un).map_err(|e| DownloadError::Failed(format!("{what} came gzipped and didn't unpack: {e}")))?;
        data = un;
    }
    let format = if data.starts_with(b"<roblox!") {
        "binary"
    } else if data.starts_with(b"<roblox") && data.get(7).is_some_and(|c| c.is_ascii_whitespace()) {
        "xml"
    } else {
        return Err(DownloadError::Failed(format!(
            "what Roblox sent for {what} isn't a place file ({} bytes, starts {:?}). Is {place} a place id (not an experience/universe id)?",
            data.len(),
            String::from_utf8_lossy(&data[..data.len().min(16)])
        )));
    };

    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| DownloadError::Failed(format!("create {}: {e}", dir.display())))?;
    }
    let tmp = out.with_extension(format!("part{}", std::process::id()));
    std::fs::write(&tmp, &data).and_then(|_| std::fs::rename(&tmp, out)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        DownloadError::Failed(format!("write {}: {e}", out.display()))
    })?;
    Ok(Downloaded { file: out.to_path_buf(), bytes: data.len() as u64, format, latest: latest_version(ep, cred, place) })
}

/// A CDN failure without its URL: the link is pre-signed (it grants the file to whoever holds it).
fn cdn_error(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, _) => format!("it answered {code}"),
        ureq::Error::Transport(t) => match t.message() {
            Some(m) => format!("{}: {}", t.kind(), clip(m)),
            None => t.kind().to_string(),
        },
    }
}

/// `<placeId>.rbxl`, or `<placeId>-v<n>.rbxl` for one version.
pub fn default_file(place: u64, version: Option<u64>) -> PathBuf {
    match version {
        Some(n) => PathBuf::from(format!("{place}-v{n}.rbxl")),
        None => PathBuf::from(format!("{place}.rbxl")),
    }
}

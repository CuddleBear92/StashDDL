//! Hydrus Network clients, reached through their Client API
//! (<https://hydrusnetwork.github.io/hydrus/client_api.html>).
//!
//! Any number of Hydrus clients can be set up, each with its own name,
//! address and access key, and all of them are watched at once: each has
//! a status (online, busy, offline, ...) that the window shows in the lower
//! left. A client is checked every half minute, and straight away when the
//! settings change or the user asks.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::Emitter;
use tokio::sync::Notify;

use crate::core::Core;
use crate::error::{Error, Result};

/// Header that carries the access key.
const KEY_HEADER: &str = "Hydrus-Client-API-Access-Key";
pub const DEFAULT_URL: &str = "http://127.0.0.1:45869";
/// How long one request may take before the client counts as unreachable.
const TIMEOUT: Duration = Duration::from_secs(15);
/// Slower than this, the client is up but busy (heavy database work,
/// imports, maintenance), and work for it should go slower.
const BUSY_MS: u64 = 2_500;
/// How often each client is checked.
const INTERVAL: Duration = Duration::from_secs(30);

/// Client API permissions StashDDL asks for, with what each is used for.
pub const PERMISSIONS: &[(u8, &str)] = &[
    (0, "import and edit URLs"),
    (1, "import and delete files"),
    (2, "edit file tags"),
    (3, "search for and fetch files"),
    (7, "edit file notes"),
    (11, "edit file times"),
    (13, "see local file paths"),
];

/// One Hydrus client as set up in Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HydrusClient {
    /// Fixed id, so creators and posts can point at a client that is renamed.
    pub id: String,
    pub name: String,
    /// The Client API address, e.g. `http://127.0.0.1:45869`.
    pub url: String,
    pub access_key: String,
    pub enabled: bool,
}

impl Default for HydrusClient {
    fn default() -> Self {
        HydrusClient {
            id: String::new(),
            name: "Hydrus".into(),
            url: DEFAULT_URL.into(),
            access_key: String::new(),
            enabled: true,
        }
    }
}

/// The Hydrus part of the settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HydrusSettings {
    pub clients: Vec<HydrusClient>,
    /// The client files go to unless a creator, post or site says otherwise.
    pub default_client: String,
    /// Send everything from My creators to Hydrus (the default client).
    pub always_push: bool,
}

impl HydrusSettings {
    /// Ids for new clients, the default pointing at a client that exists,
    /// and trimmed addresses.
    pub fn normalize(&mut self) {
        for (i, c) in self.clients.iter_mut().enumerate() {
            if c.id.trim().is_empty() {
                c.id = new_id(i);
            }
            c.name = c.name.trim().to_string();
            if c.name.is_empty() {
                c.name = "Hydrus".into();
            }
            c.url = normalize_url(&c.url);
            c.access_key = c.access_key.trim().to_string();
        }
        if !self.clients.iter().any(|c| c.id == self.default_client) {
            self.default_client = self
                .clients
                .first()
                .map(|c| c.id.clone())
                .unwrap_or_default();
        }
    }
}

fn new_id(salt: usize) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("h{:x}{salt:x}", nanos)
}

/// `127.0.0.1:45869` -> `http://127.0.0.1:45869`, without a trailing slash.
pub fn normalize_url(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    if u.is_empty() {
        return DEFAULT_URL.into();
    }
    if u.contains("://") {
        u.to_string()
    } else {
        format!("http://{u}")
    }
}

/// A tag, file or rating service in a Hydrus client.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HydrusService {
    pub key: String,
    pub name: String,
    /// Hydrus's service type number (5 local tags, 0 tag repository, 2 local
    /// files, ...).
    pub kind: i64,
    pub kind_name: String,
    /// Tags can be sent to it (a local tag service or a tag repository).
    pub tag_service: bool,
    /// A shared tag repository (e.g. the PTR), as opposed to local tags.
    pub tag_repository: bool,
}

/// What is known about a client right now.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HydrusStatus {
    pub id: String,
    pub name: String,
    /// "disabled", "checking", "online", "busy", "offline", "unauthorized"
    /// (no key, a wrong key, or missing permissions) or "error".
    pub state: String,
    pub message: String,
    pub api_version: Option<i64>,
    pub hydrus_version: Option<i64>,
    /// Name of the access key's entry in Hydrus.
    pub key_name: Option<String>,
    /// Permissions StashDDL needs that the key doesn't have.
    pub missing_permissions: Vec<String>,
    pub services: Vec<HydrusService>,
    pub latency_ms: Option<u64>,
    /// Unix time of the last check.
    pub checked_at: i64,
    /// Unix time the client was last seen online.
    pub online_since: Option<i64>,
}

impl HydrusStatus {
    fn new(c: &HydrusClient, state: &str, message: impl Into<String>) -> Self {
        HydrusStatus {
            id: c.id.clone(),
            name: c.name.clone(),
            state: state.into(),
            message: message.into(),
            api_version: None,
            hydrus_version: None,
            key_name: None,
            missing_permissions: Vec::new(),
            services: Vec::new(),
            latency_ms: None,
            checked_at: now(),
            online_since: None,
        }
    }
    pub fn is_online(&self) -> bool {
        matches!(self.state.as_str(), "online" | "busy")
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// The clients' statuses, and the loop that keeps them current.
#[derive(Default)]
pub struct Hydrus {
    status: RwLock<HashMap<String, HydrusStatus>>,
    wake: Notify,
}

impl Hydrus {
    /// Statuses in the order of the settings' client list.
    pub fn statuses(&self, settings: &HydrusSettings) -> Vec<HydrusStatus> {
        let map = self.status.read();
        settings
            .clients
            .iter()
            .map(|c| match map.get(&c.id) {
                Some(s) => {
                    let mut s = s.clone();
                    s.name = c.name.clone();
                    if !c.enabled {
                        s.state = "disabled".into();
                        s.message = "Switched off".into();
                    }
                    s
                }
                None if !c.enabled => HydrusStatus::new(c, "disabled", "Switched off"),
                None => HydrusStatus::new(c, "checking", "Connecting…"),
            })
            .collect()
    }

    /// Check every client now (settings changed, or the user asked).
    pub fn recheck(&self) {
        self.wake.notify_one();
    }
}

/// HTTP client for Hydrus: always direct (a Hydrus client is local or on
/// the user's own network, never behind the app's proxy), and accepting the
/// self-signed certificate Hydrus makes when its API is set to https.
fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .danger_accept_invalid_certs(true)
        .connect_timeout(Duration::from_secs(5))
        .timeout(TIMEOUT)
        .user_agent(concat!("StashDDL/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

/// A connection to one client's Client API.
pub struct Api {
    http: reqwest::Client,
    base: String,
    key: String,
    name: String,
}

impl Api {
    pub fn new(c: &HydrusClient) -> Result<Self> {
        Ok(Api {
            http: http()?,
            base: normalize_url(&c.url),
            key: c.access_key.clone(),
            name: c.name.clone(),
        })
    }

    async fn get(&self, path: &str, query: &[(&str, String)], key: bool) -> Result<Value> {
        let mut req = self.http.get(format!("{}{path}", self.base)).query(query);
        if key {
            req = req.header(KEY_HEADER, &self.key);
        }
        let resp = req.send().await.map_err(|e| {
            if e.is_connect() || e.is_timeout() {
                Error::Unreachable(format!("{} can't be reached at {}", self.name, self.base))
            } else {
                Error::Http(e)
            }
        })?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            let message = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
                .unwrap_or_else(|| body.chars().take(300).collect());
            return Err(match status.as_u16() {
                401 | 403 | 419 => {
                    Error::Unauthorized(format!("{}: {}", self.name, message.trim()))
                }
                code => Error::Api {
                    site: self.name.clone(),
                    status: code,
                    message,
                },
            });
        }
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&body).map_err(|_| {
            Error::Other(format!(
                "{} at {} didn't answer like a Hydrus Client API",
                self.name, self.base
            ))
        })
    }

    /// `(api version, hydrus version)`; needs no key.
    pub async fn api_version(&self) -> Result<(i64, Option<i64>)> {
        let v = self.get("/api_version", &[], false).await?;
        let api = v.get("version").and_then(Value::as_i64).ok_or_else(|| {
            Error::Other(format!(
                "{} at {} didn't answer like a Hydrus Client API",
                self.name, self.base
            ))
        })?;
        Ok((api, v.get("hydrus_version").and_then(Value::as_i64)))
    }

    /// The access key's name and the needed permissions it lacks.
    pub async fn verify_key(&self) -> Result<(Option<String>, Vec<String>)> {
        if self.key.is_empty() {
            return Err(Error::Unauthorized(format!(
                "{}: no access key yet",
                self.name
            )));
        }
        let v = self.get("/verify_access_key", &[], true).await?;
        let everything = v
            .get("permits_everything")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let have: Vec<i64> = v
            .get("basic_permissions")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default();
        let missing = if everything {
            Vec::new()
        } else {
            PERMISSIONS
                .iter()
                .filter(|(n, _)| !have.contains(&(*n as i64)))
                .map(|(_, what)| what.to_string())
                .collect()
        };
        let name = v
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| v.get("human_description").and_then(Value::as_str))
            .map(String::from);
        Ok((name, missing))
    }

    /// The client's services (tag services, file domains, ratings, ...).
    pub async fn services(&self) -> Result<Vec<HydrusService>> {
        let v = self.get("/get_services", &[], true).await?;
        Ok(parse_services(&v))
    }

    /// Ask Hydrus for a new access key. Only answers while the user has
    /// Hydrus's "add from api request" dialog open (services > review
    /// services > client api > add).
    pub async fn request_access(&self, name: &str) -> Result<String> {
        let perms: Vec<u8> = PERMISSIONS.iter().map(|(n, _)| *n).collect();
        let v = self
            .get(
                "/request_new_permissions",
                &[
                    ("name", name.to_string()),
                    ("basic_permissions", serde_json::to_string(&perms)?),
                ],
                false,
            )
            .await
            .map_err(|e| match e {
                Error::Unauthorized(_) | Error::Api { .. } => Error::Other(format!(
                    "{} didn't accept the request. In Hydrus, open services → review services → \
                     client api → add → from api request, then try again while that window is open. ({e})",
                    self.name
                )),
                e => e,
            })?;
        v.get("access_key")
            .and_then(Value::as_str)
            .map(String::from)
            .ok_or_else(|| Error::Other("Hydrus didn't send an access key".into()))
    }

    /// A full check: version, key and permissions, services, and how fast it
    /// answers.
    pub async fn check(&self, c: &HydrusClient) -> HydrusStatus {
        let mut s = HydrusStatus::new(c, "checking", "");
        let t = Instant::now();
        match self.api_version().await {
            Ok((api, hydrus)) => {
                s.api_version = Some(api);
                s.hydrus_version = hydrus;
            }
            Err(e) => {
                s.state = "offline".into();
                s.message = match e {
                    Error::Unreachable(_) => "Not running, or can't be reached".into(),
                    e => e.to_string(),
                };
                return s;
            }
        }
        match self.verify_key().await {
            Ok((name, missing)) => {
                s.key_name = name;
                s.missing_permissions = missing;
            }
            Err(Error::Unauthorized(m)) => {
                s.state = "unauthorized".into();
                s.message = if c.access_key.is_empty() {
                    "No access key: use Request access in Settings".into()
                } else {
                    format!("Access key not accepted ({m})")
                };
                return s;
            }
            Err(e) => {
                s.state = "error".into();
                s.message = e.to_string();
                return s;
            }
        }
        let services = self.services().await;
        let ms = t.elapsed().as_millis() as u64;
        s.latency_ms = Some(ms);
        match services {
            Ok(list) => s.services = list,
            Err(e) => {
                s.state = "error".into();
                s.message = e.to_string();
                return s;
            }
        }
        if !s.missing_permissions.is_empty() {
            s.state = "unauthorized".into();
            s.message = format!(
                "The access key can't {}: allow it in Hydrus (review services → client api)",
                s.missing_permissions.join(", ")
            );
        } else if ms > BUSY_MS {
            s.state = "busy".into();
            s.message = format!(
                "Answering slowly ({:.1} s): Hydrus is busy",
                ms as f64 / 1000.0
            );
        } else {
            s.state = "online".into();
            s.message = match s.hydrus_version {
                Some(v) => format!("Connected · Hydrus v{v}"),
                None => "Connected".into(),
            };
        }
        s
    }
}

/// Services from `/get_services`, in both of its answer formats: the newer
/// `{"services": {key: {name, type, type_pretty}}}` and the older lists
/// grouped by kind (`{"local_tags": [{name, service_key, type, ...}]}`).
fn parse_services(v: &Value) -> Vec<HydrusService> {
    let mut out: Vec<HydrusService> = Vec::new();
    let mut add = |key: &str, s: &Value| {
        if key.is_empty() || out.iter().any(|x| x.key == key) {
            return;
        }
        let kind = s.get("type").and_then(Value::as_i64).unwrap_or(-1);
        out.push(HydrusService {
            key: key.to_string(),
            tag_service: matches!(kind, 0 | 5),
            tag_repository: kind == 0,
            name: s
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(key)
                .to_string(),
            kind,
            kind_name: s
                .get("type_pretty")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        });
    };
    if let Some(map) = v.get("services").and_then(Value::as_object) {
        for (key, s) in map {
            add(key, s);
        }
    } else if let Some(groups) = v.as_object() {
        for list in groups.values().filter_map(Value::as_array) {
            for s in list {
                let key = s.get("service_key").and_then(Value::as_str).unwrap_or("");
                add(key, s);
            }
        }
    }
    out.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.name.cmp(&b.name)));
    out
}

/// Check one client and remember the result. Status messages go to the
/// window when something changed.
async fn check_one(core: &Arc<Core>, c: HydrusClient) {
    let mut s = match Api::new(&c) {
        Ok(api) => api.check(&c).await,
        Err(e) => HydrusStatus::new(&c, "error", e.to_string()),
    };
    let changed = {
        let mut map = core.hydrus.status.write();
        let prev = map.get(&c.id);
        s.online_since = if s.is_online() {
            prev.and_then(|p| p.online_since.filter(|_| p.is_online()))
                .or(Some(s.checked_at))
        } else {
            None
        };
        let changed = prev.is_none_or(|p| p.state != s.state || p.message != s.message);
        if changed {
            log::info!("hydrus {}: {} ({})", c.name, s.state, s.message);
        }
        map.insert(c.id.clone(), s);
        changed
    };
    if changed {
        emit(core);
    }
}

fn emit(core: &Arc<Core>) {
    let list = core.hydrus.statuses(&core.settings().hydrus);
    let _ = core.app.emit("hydrus-status", list);
}

/// Check one client now and return its status (Settings → Test connection,
/// also for a client that isn't saved yet).
pub async fn test(core: &Arc<Core>, c: HydrusClient) -> Result<HydrusStatus> {
    let api = Api::new(&c)?;
    let s = api.check(&c).await;
    // A saved client: show the fresh result everywhere.
    if core
        .settings()
        .hydrus
        .clients
        .iter()
        .any(|x| x.id == c.id && x == &c)
    {
        core.hydrus.status.write().insert(c.id.clone(), s.clone());
        emit(core);
    }
    Ok(s)
}

/// Keep every enabled client's status current.
pub fn spawn(core: Arc<Core>) {
    tauri::async_runtime::spawn(async move {
        loop {
            let settings = core.settings().hydrus;
            // Forget clients that were removed.
            let ids: Vec<&str> = settings.clients.iter().map(|c| c.id.as_str()).collect();
            let removed = {
                let mut map = core.hydrus.status.write();
                let before = map.len();
                map.retain(|id, _| ids.contains(&id.as_str()));
                before != map.len()
            };
            if removed {
                emit(&core);
            }
            let checks = settings
                .clients
                .iter()
                .filter(|c| c.enabled)
                .cloned()
                .map(|c| {
                    let core = core.clone();
                    async move { check_one(&core, c).await }
                });
            futures_util::future::join_all(checks).await;
            tokio::select! {
                _ = tokio::time::sleep(INTERVAL) => {}
                _ = core.hydrus.wake.notified() => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn normalizes_settings() {
        assert_eq!(
            normalize_url(" 127.0.0.1:45869/ "),
            "http://127.0.0.1:45869"
        );
        assert_eq!(normalize_url("https://nas:45869"), "https://nas:45869");
        assert_eq!(normalize_url(""), DEFAULT_URL);
        let mut s = HydrusSettings {
            clients: vec![
                HydrusClient {
                    name: "  ".into(),
                    ..Default::default()
                },
                HydrusClient {
                    id: "x".into(),
                    name: "NAS".into(),
                    ..Default::default()
                },
            ],
            default_client: "gone".into(),
            always_push: false,
        };
        s.normalize();
        assert!(!s.clients[0].id.is_empty());
        assert_eq!(s.clients[0].name, "Hydrus");
        assert_eq!(s.clients[1].id, "x");
        assert_eq!(s.default_client, s.clients[0].id);
    }

    #[test]
    fn reads_both_service_formats() {
        let new = serde_json::json!({"services": {
            "6c6f63616c2074616773": {"name": "my tags", "type": 5, "type_pretty": "local tag service"},
            "ptr": {"name": "public tag repository", "type": 0, "type_pretty": "hydrus tag repository"}
        }});
        let s = parse_services(&new);
        assert_eq!(s.len(), 2);
        assert!(s.iter().all(|x| x.tag_service));
        assert!(s.iter().any(|x| x.tag_repository && x.key == "ptr"));
        let old = serde_json::json!({
            "local_tags": [{"name": "my tags", "service_key": "6c6f63616c2074616773", "type": 5, "type_pretty": "local tag service"}],
            "local_files": [{"name": "my files", "service_key": "6c6f63616c2066696c6573", "type": 2, "type_pretty": "local file domain"}]
        });
        let s = parse_services(&old);
        assert_eq!(s.len(), 2);
        assert_eq!(s.iter().filter(|x| x.tag_service).count(), 1);
    }

    /// A pretend Hydrus that answers the calls a check makes.
    async fn fake_hydrus(slow_ms: u64, perms: &'static str) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                    let keyed = req
                        .to_ascii_lowercase()
                        .contains("hydrus-client-api-access-key: good");
                    let (code, body) = if path.starts_with("/api_version") {
                        (200, r#"{"version": 80, "hydrus_version": 640}"#.to_string())
                    } else if !keyed {
                        (
                            403,
                            r#"{"error": "Invalid access key!", "status_code": 403}"#.to_string(),
                        )
                    } else if path.starts_with("/verify_access_key") {
                        (
                            200,
                            format!(
                                r#"{{"name": "stashddl", "basic_permissions": {perms}, "human_description": "x"}}"#
                            ),
                        )
                    } else if path.starts_with("/get_services") {
                        tokio::time::sleep(Duration::from_millis(slow_ms)).await;
                        (200, r#"{"services": {"6c6f63616c2074616773": {"name": "my tags", "type": 5, "type_pretty": "local tag service"}}}"#.to_string())
                    } else {
                        (404, "{}".to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("127.0.0.1:{}", addr.port())
    }

    fn client(url: String, key: &str) -> HydrusClient {
        HydrusClient {
            id: "t".into(),
            name: "Test".into(),
            url,
            access_key: key.into(),
            enabled: true,
        }
    }

    #[tokio::test]
    async fn checks_a_client() {
        let all = "[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13]";
        let url = fake_hydrus(0, all).await;
        let c = client(url.clone(), "good");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "online", "{}", s.message);
        assert_eq!(s.api_version, Some(80));
        assert_eq!(s.hydrus_version, Some(640));
        assert_eq!(s.services.len(), 1);

        let c = client(url.clone(), "bad");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "unauthorized");

        let c = client(url, "");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "unauthorized");
        assert!(s.message.contains("No access key"));

        let c = client(fake_hydrus(0, "[0, 3]").await, "good");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "unauthorized");
        assert!(s.missing_permissions.iter().any(|p| p == "edit file tags"));

        let c = client(fake_hydrus(BUSY_MS + 300, all).await, "good");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "busy");

        // Nothing listening.
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let c = client(format!("127.0.0.1:{port}"), "good");
        let s = Api::new(&c).unwrap().check(&c).await;
        assert_eq!(s.state, "offline");
    }
}

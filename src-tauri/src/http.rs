//! Shared HTTP client: per-site rate gate, retry with backoff, session cookies
//! and a SQLite-backed JSON response cache that also serves stale data when
//! offline.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::RwLock;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, COOKIE, RETRY_AFTER, SET_COOKIE};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use serde_json::Value;

use crate::db::{now, Db};
use crate::error::{Error, Result};
use crate::settings::Settings;
use crate::sites::{Family, SiteId};

pub const USER_AGENT: &str = concat!("StashDDL/", env!("CARGO_PKG_VERSION"));
const MAX_RETRIES: u32 = 4;

pub struct Http {
    /// Both clients are rebuilt when the proxy setting changes.
    clients: RwLock<Clients>,
    proxy: RwLock<crate::settings::ProxySettings>,
    db: Db,
    cookies: RwLock<HashMap<SiteId, String>>,
    /// Logged-in sessions on file hosts (e.g. MEGA's session ID), by host key.
    host_sessions: RwLock<HashMap<String, String>>,
    bases: RwLock<HashMap<SiteId, String>>,
    gates: HashMap<SiteId, tokio::sync::Mutex<Instant>>,
    /// Minimum pause between API requests, per site (ms).
    min_interval_ms: HashMap<SiteId, AtomicU64>,
}

#[derive(Clone)]
struct Clients {
    client: reqwest::Client,
    /// For file downloads: no automatic gzip/brotli decoding, so Content-Length
    /// and Range offsets always refer to the real file bytes.
    dl_client: reqwest::Client,
}

impl Clients {
    fn build(proxy: &crate::settings::ProxySettings) -> Result<Self> {
        let p = |b| crate::proxy::apply(b, proxy);
        let client = p(reqwest::Client::builder())?
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(8)
            .build()?;
        let dl_client = p(reqwest::Client::builder())?
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(20))
            // A stalled transfer errors out and gets resumed with Range.
            .read_timeout(Duration::from_secs(45))
            .no_gzip()
            .no_brotli()
            .pool_max_idle_per_host(8)
            .build()?;
        Ok(Clients { client, dl_client })
    }
}

impl Http {
    /// The client for API requests and pages.
    pub fn client(&self) -> reqwest::Client {
        self.clients.read().client.clone()
    }

    /// The client for file downloads (no content decoding).
    pub fn dl_client(&self) -> reqwest::Client {
        self.clients.read().dl_client.clone()
    }

    /// A client builder with the proxy setting applied, for clients of
    /// their own (separate cookies, no redirects, ...).
    pub fn builder(&self) -> Result<reqwest::ClientBuilder> {
        crate::proxy::apply(reqwest::Client::builder(), &self.proxy.read())
    }

    /// The proxy setting in use.
    pub fn proxy(&self) -> crate::settings::ProxySettings {
        self.proxy.read().clone()
    }

    pub fn new(db: Db) -> Result<Self> {
        let proxy = crate::settings::ProxySettings::default();
        let clients = Clients::build(&proxy)?;
        let gates = SiteId::ALL
            .iter()
            .map(|s| {
                (
                    *s,
                    tokio::sync::Mutex::new(Instant::now() - Duration::from_secs(10)),
                )
            })
            .collect();
        Ok(Http {
            clients: RwLock::new(clients),
            proxy: RwLock::new(proxy),
            db,
            cookies: RwLock::new(HashMap::new()),
            host_sessions: RwLock::new(HashMap::new()),
            bases: RwLock::new(HashMap::new()),
            gates,
            min_interval_ms: SiteId::ALL
                .iter()
                .map(|s| {
                    (
                        *s,
                        AtomicU64::new(crate::settings::SiteLimits::default_for(*s).api_gap_ms),
                    )
                })
                .collect(),
        })
    }

    pub fn apply_settings(&self, s: &Settings) {
        if *self.proxy.read() != s.proxy {
            match Clients::build(&s.proxy) {
                Ok(c) => {
                    *self.clients.write() = c;
                    *self.proxy.write() = s.proxy.clone();
                }
                // Checked before saving; keep the working clients.
                Err(e) => log::warn!("proxy setting not applied: {e}"),
            }
        }
        for site in SiteId::ALL {
            self.min_interval_ms[&site].store(s.limits(site).api_gap_ms, Ordering::Relaxed);
        }
        let mut bases = self.bases.write();
        bases.clear();
        for site in SiteId::ALL {
            if let Some(b) = s.base_urls.get(site.as_str()) {
                let b = b.trim().trim_end_matches('/');
                if b.starts_with("https://") || b.starts_with("http://") {
                    bases.insert(site, b.to_string());
                }
            }
        }
    }

    pub fn base(&self, site: SiteId) -> String {
        self.bases
            .read()
            .get(&site)
            .cloned()
            .unwrap_or_else(|| site.default_base().to_string())
    }

    /// Host of the site's base URL, e.g. "kemono.cr".
    pub fn host(&self, site: SiteId) -> String {
        let base = self.base(site);
        base.split("://")
            .nth(1)
            .unwrap_or(&base)
            .split('/')
            .next()
            .unwrap_or("")
            .to_string()
    }

    pub fn set_cookies(&self, site: SiteId, cookies: Option<String>) {
        let mut map = self.cookies.write();
        match cookies {
            Some(c) if !c.is_empty() => {
                map.insert(site, c);
            }
            _ => {
                map.remove(&site);
            }
        }
    }

    pub fn set_host_session(&self, host: &str, session: Option<String>) {
        let mut map = self.host_sessions.write();
        match session {
            Some(s) if !s.is_empty() => {
                map.insert(host.to_string(), s);
            }
            _ => {
                map.remove(host);
            }
        }
    }

    pub fn host_session(&self, host: &str) -> Option<String> {
        self.host_sessions.read().get(host).cloned()
    }

    /// The password that opened a passworded external link (see the
    /// `link_passwords` table).
    /// A small value kept across restarts (in the settings table, under
    /// `state:{key}`).
    pub fn stored(&self, key: &str) -> Option<String> {
        self.db
            .conn()
            .ok()?
            .query_row("SELECT value FROM settings WHERE key = ?1", [format!("state:{key}")], |r| r.get(0))
            .ok()
    }

    pub fn store(&self, key: &str, value: &str) {
        if let Ok(c) = self.db.conn() {
            let _ = c.execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                [format!("state:{key}"), value.to_string()],
            );
        }
    }

    pub fn link_password(&self, link: &str) -> Option<String> {
        self.db
            .conn()
            .ok()?
            .query_row(
                "SELECT password FROM link_passwords WHERE link = ?1",
                [link],
                |r| r.get(0),
            )
            .ok()
    }

    pub fn set_link_password(&self, link: &str, password: &str) {
        if let Ok(c) = self.db.conn() {
            let _ = c.execute(
                "INSERT OR REPLACE INTO link_passwords (link, password, found_at) VALUES (?1, ?2, ?3)",
                r2d2_sqlite::rusqlite::params![link, password, now()],
            );
        }
    }

    pub fn has_session(&self, site: SiteId) -> bool {
        self.cookies.read().contains_key(&site)
    }

    /// True when `url` belongs to one of the configured sites (or a subdomain).
    pub fn is_known_host(&self, url: &str) -> bool {
        let host = url
            .split("://")
            .nth(1)
            .and_then(|r| r.split(['/', '?', ':']).next())
            .unwrap_or("");
        SiteId::ALL.iter().any(|s| {
            let h = self.host(*s);
            !h.is_empty() && (host == h || host.ends_with(&format!(".{h}")))
        })
    }

    async fn gate(&self, site: SiteId) {
        let min = Duration::from_millis(self.min_interval_ms[&site].load(Ordering::Relaxed));
        let mut last = self.gates[&site].lock().await;
        let elapsed = last.elapsed();
        if elapsed < min {
            tokio::time::sleep(min - elapsed).await;
        }
        *last = Instant::now();
    }

    fn api_headers(&self, site: SiteId) -> HeaderMap {
        let mut h = HeaderMap::new();
        // The Kemono-family DDoS-Guard setup only lets JSON through to scripted
        // clients when they ask for text/css (documented on the site itself).
        let accept = match site.family() {
            Family::Kemono => "text/css",
            Family::OnlyHaven => "application/json",
        };
        h.insert(ACCEPT, HeaderValue::from_static(accept));
        if let Some(c) = self.cookies.read().get(&site) {
            if let Ok(v) = HeaderValue::from_str(c) {
                h.insert(COOKIE, v);
            }
        }
        h
    }

    /// Send an API request with rate limiting and retries. Non-2xx responses
    /// become `Error::Api` / `Error::Unauthorized`.
    pub async fn api(
        &self,
        site: SiteId,
        method: Method,
        url: &str,
        body: Option<&Value>,
    ) -> Result<Response> {
        let mut attempt = 0;
        loop {
            self.gate(site).await;
            let mut req: RequestBuilder = self
                .client()
                .request(method.clone(), url)
                .headers(self.api_headers(site));
            if let Some(b) = body {
                req = req.json(b);
            }
            let res = req.send().await;
            match res {
                Ok(r) if r.status().is_success() => return Ok(r),
                Ok(r) if retryable(r.status()) && attempt < MAX_RETRIES => {
                    let wait = r
                        .headers()
                        .get(RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .map(Duration::from_secs)
                        .unwrap_or_else(|| backoff(attempt));
                    log::warn!(
                        "{} {} -> {}, retrying in {:?}",
                        site.as_str(),
                        url,
                        r.status(),
                        wait
                    );
                    tokio::time::sleep(wait.min(Duration::from_secs(60))).await;
                }
                Ok(r) => return Err(api_error(site, r).await),
                Err(e) if (e.is_connect() || e.is_timeout()) && attempt < MAX_RETRIES => {
                    log::warn!("{} {} failed ({e}), retrying", site.as_str(), url);
                    tokio::time::sleep(backoff(attempt)).await;
                }
                Err(e) => return Err(e.into()),
            }
            attempt += 1;
        }
    }

    /// GET JSON with the response cache. A fresh cached copy (younger than
    /// `ttl`) is returned without a request; if the request fails, a stale copy
    /// is used when there is one.
    pub async fn get_json(&self, site: SiteId, url: &str, ttl: Option<Duration>) -> Result<Value> {
        // Responses can differ when logged in, so the cache is keyed per session state.
        let key = format!("{}|{}|{}", site.as_str(), self.has_session(site) as u8, url);
        let cached = if ttl.is_some() {
            self.db.cache_get(&key)?
        } else {
            None
        };
        if let (Some(ttl), Some((body, fetched))) = (ttl, &cached) {
            if now() - fetched < ttl.as_secs() as i64 {
                if let Ok(v) = serde_json::from_slice(body) {
                    return Ok(v);
                }
            }
        }
        match self.fetch_bytes(site, url).await {
            Ok(bytes) => {
                let v: Value = serde_json::from_slice(&bytes)?;
                if ttl.is_some() {
                    self.db.cache_put(&key, &bytes)?;
                }
                Ok(v)
            }
            Err(
                e @ (Error::Http(_)
                | Error::Api {
                    status: 500..=599, ..
                }),
            ) => match cached {
                Some((body, _)) => {
                    log::warn!("serving stale cache for {url}: {e}");
                    Ok(serde_json::from_slice(&body)?)
                }
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    /// GET a page as text (HTML), cached like `get_json`.
    pub async fn get_text(&self, site: SiteId, url: &str, ttl: Duration) -> Result<String> {
        let key = format!("{}|{}|{}", site.as_str(), self.has_session(site) as u8, url);
        let cached = self.db.cache_get(&key)?;
        if let Some((body, fetched)) = &cached {
            if now() - fetched < ttl.as_secs() as i64 {
                return Ok(String::from_utf8_lossy(body).into_owned());
            }
        }
        match self.fetch_bytes(site, url).await {
            Ok(bytes) => {
                self.db.cache_put(&key, &bytes)?;
                Ok(String::from_utf8_lossy(&bytes).into_owned())
            }
            Err(e @ Error::Http(_)) => match cached {
                Some((body, _)) => Ok(String::from_utf8_lossy(&body).into_owned()),
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    async fn fetch_bytes(&self, site: SiteId, url: &str) -> Result<Vec<u8>> {
        let r = self.api(site, Method::GET, url, None).await?;
        let b = r.bytes().await?;
        crate::activity::received(b.len());
        Ok(b.to_vec())
    }

    /// POST JSON and return the "name=value" cookie pairs the server set.
    pub async fn post_for_cookies(&self, site: SiteId, url: &str, body: &Value) -> Result<String> {
        self.gate(site).await;
        let r = self
            .client()
            .post(url)
            .headers(self.api_headers(site))
            .json(body)
            .send()
            .await?;
        if !r.status().is_success() {
            return Err(api_error(site, r).await);
        }
        let cookies: Vec<String> = r
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|v| v.split(';').next())
            .map(|kv| kv.trim().to_string())
            // DDoS-Guard cookies are short-lived and not part of the session.
            .filter(|kv| !kv.is_empty() && !kv.starts_with("__ddg"))
            .collect();
        Ok(cookies.join("; "))
    }
}

fn retryable(s: StatusCode) -> bool {
    matches!(s.as_u16(), 429 | 500 | 502 | 503 | 504 | 520..=524)
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(1000 * 2u64.pow(attempt))
}

async fn api_error(site: SiteId, r: Response) -> Error {
    let status = r.status().as_u16();
    if status == 401 {
        // A session that stopped working: renewed with the saved password.
        crate::logins::lost(crate::logins::SITE, site.as_str());
        return Error::Unauthorized(site.label().to_string());
    }
    if status == 404 {
        return Error::NotFound;
    }
    let text = r.text().await.unwrap_or_default();
    let message = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| {
            v.get("error")
                .or_else(|| v.get("message"))
                .and_then(|m| m.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| text.chars().take(200).collect());
    Error::Api {
        site: site.label().to_string(),
        status,
        message,
    }
}

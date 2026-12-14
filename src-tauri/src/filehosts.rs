//! More file hosts posts link to: MediaFire, Bunkr, KrakenFiles,
//! Workupload, files.fm and OneDrive. Each gives a stable link form
//! (`canonical`), its files (`list`) and a fresh direct download
//! (`source`). The rest (detection, ranking, downloading) is in
//! `external.rs`.

use std::sync::{Arc, LazyLock};

use base64::Engine;
use regex::Regex;
use reqwest::header::{ACCEPT, REFERER, USER_AGENT};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::external::{html_unescape, ExtFile, Host, Source};
use crate::http::Http;

/// Some hosts show their download page only to browsers.
pub(crate) const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// Most files listed from one link (folders can be huge).
const MAX_FILES: usize = 1000;
/// How deep subfolders are followed.
const MAX_DEPTH: u8 = 5;

fn removed(host: Host) -> Error {
    Error::other(format!("removed from {}", host.label()))
}

fn direct(url: String, headers: Vec<(&'static str, String)>) -> Source {
    Source {
        url,
        range_in_path: false,
        size: None,
        mega: None,
        api_key: None,
        headers,
    }
}

/// The stable form of a link of one of these hosts.
pub fn canonical(host: Host, url: &str) -> Option<String> {
    match host {
        Host::Mediafire => {
            static MF: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?i)mediafire\.com/(?:(?:file|file_premium|view|download)/([a-z0-9]+)|folder/([a-z0-9]+)|\?([a-z0-9]{8,})(?:$|[/#&]))").unwrap()
            });
            let c = MF.captures(url)?;
            Some(match (c.get(1).or(c.get(3)), c.get(2)) {
                (Some(k), _) => format!("{MEDIAFIRE}file/{}", k.as_str().to_lowercase()),
                (_, Some(k)) => format!("{MEDIAFIRE}folder/{}", k.as_str().to_lowercase()),
                _ => return None,
            })
        }
        Host::Bunkr => {
            let (kind, id, file) = bunkr_parts(url)?;
            Some(match (kind, file) {
                ("a", _) => format!("{BUNKR}a/{id}"),
                (_, Some(f)) => format!("{BUNKR}f/{id}#{f}"),
                _ => format!("{BUNKR}f/{id}"),
            })
        }
        Host::Krakenfiles => {
            static KF: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?i)krakenfiles\.com/(?:view|embed-video)/([a-z0-9]+)").unwrap()
            });
            let h = KF.captures(url)?[1].to_lowercase();
            Some(format!("https://krakenfiles.com/view/{h}/file.html"))
        }
        Host::Workupload => {
            let (kind, id) = workupload_parts(url)?;
            Some(format!("{WORKUPLOAD}{kind}/{id}"))
        }
        Host::FilesFm => {
            static FM: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(
                    r"(?i)files\.fm/(?:u/([a-z0-9]+)|f/([a-z0-9]+)|down\.php\?i=([a-z0-9]+))",
                )
                .unwrap()
            });
            let c = FM.captures(url)?;
            Some(match (c.get(1), c.get(2).or(c.get(3))) {
                (Some(u), _) => format!("{FILESFM}u/{}", u.as_str()),
                (_, Some(f)) => format!("{FILESFM}f/{}", f.as_str()),
                _ => return None,
            })
        }
        Host::OneDrive => {
            // Share links carry their own key; keep them as they are.
            let lower = url.to_ascii_lowercase();
            let host = lower.split("://").nth(1)?.split(['/', '?', '#']).next()?;
            let ok = if host == "1drv.ms" {
                url.split("1drv.ms/").nth(1).is_some_and(|p| p.len() > 3)
            } else {
                ["redeem=", "authkey=", "resid=", "/redir?", "?id="]
                    .iter()
                    .any(|k| lower.contains(k))
            };
            ok.then(|| url.to_string())
        }
        Host::Webmshare => Some(format!("{WEBMSHARE}{}", webmshare_id(url)?)),
        Host::Pixhost => {
            let (kind, rest) = pixhost_parts(url)?;
            Some(format!("{PIXHOST}{kind}/{rest}"))
        }
        Host::Pornhub => Some(format!("{PORNHUB}view_video.php?viewkey={}", pornhub_key(url)?)),
        // The whole link: its query is the signature that opens it.
        Host::Patreon => {
            let path = url.split("://").nth(1)?.split_once('/')?.1;
            (path.contains('.') && url.contains("token-")).then(|| url.split('#').next().unwrap_or(url).to_string())
        }
        Host::CatboxCloud => {
            let (base, aid, file) = catboxcloud_parts(url)?;
            Some(match file {
                Some(f) => format!("{base}view?aid={aid}#{f}"),
                None => format!("{base}view?aid={aid}"),
            })
        }
        _ => None,
    }
}

/// The files behind a link of one of these hosts.
/// `passwords` are the post's, tried on a passworded link (Workupload,
/// files.fm); the one that works is kept for the downloads.
pub async fn list(
    http: &Http,
    host: Host,
    link: &str,
    passwords: &[String],
) -> Result<Vec<ExtFile>> {
    match host {
        Host::Mediafire => mediafire_list(http, link).await,
        Host::Bunkr => bunkr_list(http, link).await,
        Host::Krakenfiles => krakenfiles_list(http, link).await,
        Host::Workupload => workupload_list(http, link, passwords).await,
        Host::FilesFm => filesfm_list(http, link, passwords).await,
        Host::OneDrive => onedrive_list(http, link).await,
        Host::CatboxCloud => catboxcloud_list(http, link, passwords).await,
        Host::Webmshare => webmshare_list(http, link).await,
        Host::Pixhost => pixhost_list(http, link).await,
        Host::Pornhub => pornhub_list(http, link).await,
        Host::Patreon => patreon_list(link),
        _ => Err(Error::other("not a supported file host")),
    }
}

/// A fresh direct download for a file link of one of these hosts.
pub async fn source(http: &Http, host: Host, link: &str) -> Result<Source> {
    match host {
        Host::Mediafire => mediafire_source(http, link).await,
        Host::Bunkr => Ok(bunkr_source(http, link).await?.0),
        Host::Krakenfiles => krakenfiles_source(http, link).await,
        Host::Workupload => workupload_source(http, link).await,
        Host::FilesFm => filesfm_source(http, link).await,
        Host::OneDrive => onedrive_source(http, link).await,
        Host::CatboxCloud => catboxcloud_source(http, link).await,
        Host::Webmshare => webmshare_source(http, link).await,
        Host::Pixhost => pixhost_source(http, link).await,
        Host::Pornhub => pornhub_source(http, link).await,
        Host::Patreon => {
            patreon_list(link)?;
            Ok(direct(link.to_string(), vec![("User-Agent", BROWSER_UA.to_string())]))
        }
        _ => Err(Error::other("not a supported file host")),
    }
}

// ---- page helpers ------------------------------------------------------------

/// The value of an attribute in one HTML tag.
fn attr(tag: &str, name: &str) -> Option<String> {
    let re = Regex::new(&format!(
        r#"(?is)\s{}\s*=\s*(?:"([^"]*)"|'([^']*)')"#,
        regex::escape(name)
    ))
    .ok()?;
    let c = re.captures(tag)?;
    Some(html_unescape(c.get(1).or(c.get(2))?.as_str()))
}

/// A form on a page that holds `marker` (a field name): where it goes,
/// whether it's a POST, and its fields with their values.
pub(crate) struct PageForm {
    pub(crate) action: Option<String>,
    pub(crate) post: bool,
    pub(crate) fields: Vec<(String, String)>,
}

pub(crate) fn page_form(page: &str, marker: &str) -> Option<PageForm> {
    static FORM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)(<form\b[^>]*>)(.*?)</form>"#).unwrap());
    static INPUT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<(?:input|button)\b[^>]*>").unwrap());
    let c = FORM.captures_iter(page).find(|c| c[0].contains(marker))?;
    let fields = INPUT
        .find_iter(&c[2])
        .filter_map(|i| {
            let tag = i.as_str();
            let kind = attr(tag, "type").unwrap_or_default().to_ascii_lowercase();
            if matches!(kind.as_str(), "checkbox" | "radio") && !tag.contains("checked") {
                return None;
            }
            Some((attr(tag, "name")?, attr(tag, "value").unwrap_or_default()))
        })
        .collect();
    Some(PageForm {
        action: attr(&c[1], "action").filter(|a| !a.trim().is_empty() && !a.starts_with('#')),
        post: attr(&c[1], "method").is_none_or(|m| !m.eq_ignore_ascii_case("get")),
        fields,
    })
}

/// Fill a form's password field(s) (names containing `field`) and send it
/// from `page_url`; the page that comes back.
async fn submit_password(
    c: &reqwest::Client,
    page_url: &str,
    form: &PageForm,
    field: &str,
    password: &str,
) -> Result<String> {
    let fields: Vec<(String, String)> = form
        .fields
        .iter()
        .map(|(k, v)| {
            if k.contains(field) {
                (k.clone(), password.to_string())
            } else {
                (k.clone(), v.clone())
            }
        })
        .collect();
    let to = match &form.action {
        Some(a) => reqwest::Url::parse(page_url)
            .and_then(|u| u.join(a))
            .map(|u| u.to_string())
            .unwrap_or_else(|_| page_url.to_string()),
        None => page_url.to_string(),
    };
    let req = if form.post {
        c.post(&to).form(&fields)
    } else {
        c.get(&to).query(&fields)
    };
    Ok(req.header(REFERER, page_url).send().await?.text().await?)
}

/// A browser-like session with its own cookies (bot checks and unlocked
/// passwords are kept in cookies).
fn session(http: &Http) -> Result<(reqwest::Client, Arc<reqwest::cookie::Jar>)> {
    let jar = Arc::new(reqwest::cookie::Jar::default());
    let c = http
        .builder()?
        .cookie_provider(jar.clone())
        .user_agent(BROWSER_UA)
        .connect_timeout(std::time::Duration::from_secs(20))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()?;
    Ok((c, jar))
}

/// The passwords to try: the one that opened the link before, then the
/// post's.
fn candidates(http: &Http, key: &str, passwords: &[String]) -> Vec<String> {
    let mut out: Vec<String> = http.link_password(key).into_iter().collect();
    for p in passwords {
        if !p.is_empty() && !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

/// The `og:title` of a page.
fn og_title(page: &str) -> Option<String> {
    static OG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<meta\b[^>]*property\s*=\s*["']og:title["'][^>]*>"#).unwrap()
    });
    attr(OG.find(page)?.as_str(), "content").filter(|t| !t.trim().is_empty())
}

/// A size as hosts write it ("12.3 MB", "1,5 GB", "512 B") in bytes.
fn size_text(s: &str) -> Option<i64> {
    static SIZE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(\d+(?:[.,]\d+)?)\s*(b|bytes?|[kmgt]i?b?)\b").unwrap());
    let c = SIZE.captures(s.trim())?;
    let n: f64 = c[1].replace(',', ".").parse().ok()?;
    let unit = c[2].to_ascii_lowercase();
    let pow = match unit.chars().next()? {
        'k' => 1,
        'm' => 2,
        'g' => 3,
        't' => 4,
        _ => 0,
    };
    Some((n * 1024f64.powi(pow)).round() as i64)
}

async fn get_page(http: &Http, url: &str, host: Host) -> Result<String> {
    let resp = http
        .client()
        .get(url)
        .header(USER_AGENT, BROWSER_UA)
        .send()
        .await?;
    let status = resp.status().as_u16();
    if status == 404 || status == 410 {
        return Err(removed(host));
    }
    if !(200..300).contains(&status) {
        return Err(Error::Api {
            site: host.label().into(),
            status,
            message: format!("HTTP {status}"),
        });
    }
    Ok(resp.text().await?)
}

fn one_file(url: &str, name: String, size: Option<i64>, host: Host) -> ExtFile {
    ExtFile { url: url.to_string(), name, size, host, sha256: None, md5: None, uploaded: None }
}

/// A file name made safe from a title.
fn title_name(title: &str, ext: &str) -> Option<String> {
    let t: String = html_unescape(title)
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { ' ' } else { c })
        .collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let t: String = t.chars().take(150).collect();
    (!t.is_empty()).then(|| format!("{t}.{ext}"))
}

// ---- webmshare -----------------------------------------------------------------

const WEBMSHARE: &str = "https://webmshare.com/";

/// `webmshare.com/AZj1d`, `webmshare.com/play/AZj1d`, `s1.webmshare.com/AZj1d.webm`.
fn webmshare_id(url: &str) -> Option<String> {
    static ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)webmshare\.com/(?:play/|download(?:-webm)?/)?([A-Za-z0-9]{4,12})(?:\.webm)?(?:[/?#]|$)").unwrap()
    });
    let id = ID.captures(url)?[1].to_string();
    (!matches!(id.to_ascii_lowercase().as_str(), "upload" | "login" | "register" | "about" | "terms" | "contact" | "privacy")).then_some(id)
}

fn webmshare_video(page: &str) -> Option<String> {
    static OG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<meta\b[^>]*property\s*=\s*["']og:video(?::url|:secure_url)?["'][^>]*>"#).unwrap()
    });
    static SRC: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)<source\b[^>]*\bsrc\s*=\s*["']([^"']+\.webm[^"']*)["']"#).unwrap());
    OG.find_iter(page)
        .filter_map(|m| attr(m.as_str(), "content"))
        .chain(SRC.captures_iter(page).map(|c| c[1].to_string()))
        .map(|u| if u.starts_with("//") { format!("https:{u}") } else { u })
        .find(|u| u.starts_with("http"))
}

async fn webmshare_list(http: &Http, link: &str) -> Result<Vec<ExtFile>> {
    let id = webmshare_id(link).ok_or_else(|| Error::other("not a webmshare link"))?;
    let page = get_page(http, &format!("{WEBMSHARE}{id}"), Host::Webmshare).await?;
    if webmshare_video(&page).is_none() {
        return Err(removed(Host::Webmshare));
    }
    let name = og_title(&page)
        .filter(|t| !t.to_lowercase().contains("webmshare"))
        .and_then(|t| title_name(&t, "webm"))
        .unwrap_or_else(|| format!("{id}.webm"));
    Ok(vec![one_file(&format!("{WEBMSHARE}{id}"), name, None, Host::Webmshare)])
}

async fn webmshare_source(http: &Http, link: &str) -> Result<Source> {
    let id = webmshare_id(link).ok_or_else(|| Error::other("not a webmshare link"))?;
    let page = get_page(http, &format!("{WEBMSHARE}{id}"), Host::Webmshare).await?;
    let url = webmshare_video(&page).unwrap_or_else(|| format!("https://s1.webmshare.com/{id}.webm"));
    Ok(direct(url, vec![("User-Agent", BROWSER_UA.to_string()), ("Referer", format!("{WEBMSHARE}{id}"))]))
}

// ---- Pixhost -------------------------------------------------------------------

const PIXHOST: &str = "https://pixhost.to/";
/// The cookies Pixhost's pages want before they show the picture.
const PIXHOST_COOKIE: &str = "pixhostads=1; pixhosttest=1";

/// ("gallery", id) or ("show", "{dir}/{file}"); picture and thumbnail
/// links (`img12.pixhost.to/images/...`, `t12.pixhost.to/thumbs/...`) are
/// their show page.
fn pixhost_parts(url: &str) -> Option<(&'static str, String)> {
    static P: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)pixhost\.to/(?:(gallery)/([A-Za-z0-9]+)|(?:show|images|thumbs)/(\d+/[^/?#\s]+))").unwrap()
    });
    let c = P.captures(url)?;
    match (c.get(2), c.get(3)) {
        (Some(g), _) => Some(("gallery", g.as_str().to_string())),
        (_, Some(f)) => Some(("show", f.as_str().to_string())),
        _ => None,
    }
}

/// The picture's name: the file part after its number (`706379292_grace-1.png`).
fn pixhost_name(show: &str) -> String {
    let file = show.rsplit('/').next().unwrap_or(show);
    let file = percent_decode(file);
    match file.split_once('_') {
        Some((n, rest)) if n.bytes().all(|b| b.is_ascii_digit()) && !rest.is_empty() => rest.to_string(),
        _ => file,
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The pictures of a gallery page, as show links, in order.
fn pixhost_gallery(page: &str) -> Vec<String> {
    static SHOW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)pixhost\.to/show/(\d+/[^"'\s<>?#]+)"#).unwrap());
    let mut out: Vec<String> = Vec::new();
    for c in SHOW.captures_iter(page) {
        let s = c[1].to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// The full picture on a show page.
fn pixhost_image(page: &str) -> Option<String> {
    static IMG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)https?://img\d+\.pixhost\.to/images/[^"'\s<>]+"#).unwrap());
    IMG.find(page).map(|m| html_unescape(m.as_str()))
}

async fn pixhost_page(http: &Http, url: &str) -> Result<String> {
    let resp = http
        .client()
        .get(url)
        .header(USER_AGENT, BROWSER_UA)
        .header(reqwest::header::COOKIE, PIXHOST_COOKIE)
        .send()
        .await?;
    match resp.status().as_u16() {
        404 | 410 => Err(removed(Host::Pixhost)),
        s if !(200..300).contains(&s) => Err(Error::Api { site: "Pixhost".into(), status: s, message: format!("HTTP {s}") }),
        _ => Ok(resp.text().await?),
    }
}

async fn pixhost_list(http: &Http, link: &str) -> Result<Vec<ExtFile>> {
    let (kind, rest) = pixhost_parts(link).ok_or_else(|| Error::other("not a Pixhost link"))?;
    if kind == "show" {
        return Ok(vec![one_file(&format!("{PIXHOST}show/{rest}"), pixhost_name(&rest), None, Host::Pixhost)]);
    }
    let page = pixhost_page(http, &format!("{PIXHOST}gallery/{rest}")).await?;
    let shows = pixhost_gallery(&page);
    if shows.is_empty() {
        return Err(removed(Host::Pixhost));
    }
    Ok(shows
        .into_iter()
        .take(MAX_FILES)
        .map(|s| one_file(&format!("{PIXHOST}show/{s}"), pixhost_name(&s), None, Host::Pixhost))
        .collect())
}

async fn pixhost_source(http: &Http, link: &str) -> Result<Source> {
    let (_, rest) = pixhost_parts(link).ok_or_else(|| Error::other("not a Pixhost link"))?;
    let show = format!("{PIXHOST}show/{rest}");
    let page = pixhost_page(http, &show).await?;
    let url = pixhost_image(&page).ok_or_else(|| removed(Host::Pixhost))?;
    Ok(direct(url, vec![("User-Agent", BROWSER_UA.to_string()), ("Referer", show)]))
}

// ---- Pornhub -------------------------------------------------------------------

const PORNHUB: &str = "https://www.pornhub.com/";
/// What Pornhub's pages want to show a video: past the age notice, desktop.
const PORNHUB_COOKIE: &str = "accessAgeDisclaimerPH=1; accessAgeDisclaimerUK=1; accessPH=1; age_verified=1; platform=pc";

fn pornhub_key(url: &str) -> Option<String> {
    static K: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)pornhub\.com/(?:view_video\.php\?(?:[^#]*&)?viewkey=|embed/)([A-Za-z0-9]+)").unwrap());
    Some(K.captures(url)?[1].to_string())
}

async fn pornhub_page(http: &Http, url: &str) -> Result<String> {
    let resp = http
        .client()
        .get(url)
        .header(USER_AGENT, BROWSER_UA)
        .header(reqwest::header::COOKIE, PORNHUB_COOKIE)
        .send()
        .await?;
    match resp.status().as_u16() {
        404 | 410 => Err(removed(Host::Pornhub)),
        451 => Err(Error::other("Pornhub isn't available where you are")),
        s if !(200..300).contains(&s) => Err(Error::Api { site: "Pornhub".into(), status: s, message: format!("HTTP {s}") }),
        _ => Ok(resp.text().await?),
    }
}

/// The video's title, and its media list (`mediaDefinitions`): links to
/// MP4 lists (`get_media`) or files, with their format.
fn pornhub_media(page: &str) -> (Option<String>, Vec<(String, String)>) {
    static TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""video_title"\s*:\s*"((?:[^"\\]|\\.)*)""#).unwrap());
    static DEF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\{[^{}]*?"format"\s*:\s*"(\w+)"[^{}]*?"videoUrl"\s*:\s*"((?:[^"\\]|\\.)*)"[^{}]*\}|\{[^{}]*?"videoUrl"\s*:\s*"((?:[^"\\]|\\.)*)"[^{}]*?"format"\s*:\s*"(\w+)"[^{}]*\}"#).unwrap()
    });
    let unjson = |s: &str| serde_json::from_str::<String>(&format!("\"{s}\"")).unwrap_or_else(|_| s.replace("\\/", "/"));
    let title = TITLE.captures(page).map(|c| unjson(&c[1])).filter(|t| !t.trim().is_empty()).or_else(|| og_title(page));
    let defs = DEF
        .captures_iter(page)
        .filter_map(|c| {
            let (f, u) = match (c.get(1), c.get(2), c.get(3), c.get(4)) {
                (Some(f), Some(u), _, _) => (f.as_str(), u.as_str()),
                (_, _, Some(u), Some(f)) => (f.as_str(), u.as_str()),
                _ => return None,
            };
            let u = unjson(u);
            (!u.is_empty()).then(|| (f.to_lowercase(), u))
        })
        .collect();
    (title, defs)
}

async fn pornhub_list(http: &Http, link: &str) -> Result<Vec<ExtFile>> {
    let key = pornhub_key(link).ok_or_else(|| Error::other("not a Pornhub video link"))?;
    let url = format!("{PORNHUB}view_video.php?viewkey={key}");
    let page = pornhub_page(http, &url).await?;
    let (title, defs) = pornhub_media(&page);
    if defs.is_empty() {
        return Err(if page.contains("video-unavailable") || page.to_lowercase().contains("has been removed") {
            removed(Host::Pornhub)
        } else {
            Error::other("Pornhub didn't show the video (removed, private, or blocked where you are)")
        });
    }
    let name = title.and_then(|t| title_name(&t, "mp4")).unwrap_or_else(|| format!("{key}.mp4"));
    Ok(vec![one_file(&url, name, None, Host::Pornhub)])
}

/// The best MP4: from the `get_media` list (highest quality), else a plain
/// MP4 in the media list.
async fn pornhub_source(http: &Http, link: &str) -> Result<Source> {
    let key = pornhub_key(link).ok_or_else(|| Error::other("not a Pornhub video link"))?;
    let page_url = format!("{PORNHUB}view_video.php?viewkey={key}");
    let page = pornhub_page(http, &page_url).await?;
    let (_, defs) = pornhub_media(&page);
    let headers = || {
        vec![
            ("User-Agent", BROWSER_UA.to_string()),
            ("Referer", page_url.clone()),
            ("Cookie", PORNHUB_COOKIE.to_string()),
        ]
    };
    if let Some((_, list)) = defs.iter().find(|(f, u)| f == "mp4" && u.contains("get_media")) {
        let v: Value = http
            .client()
            .get(list)
            .header(USER_AGENT, BROWSER_UA)
            .header(REFERER, &page_url)
            .header(reqwest::header::COOKIE, PORNHUB_COOKIE)
            .send()
            .await?
            .json()
            .await?;
        let best = v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let u = m["videoUrl"].as_str().filter(|u| u.starts_with("http"))?;
                let q = match &m["quality"] {
                    Value::String(s) => s.parse::<i64>().unwrap_or(0),
                    Value::Number(n) => n.as_i64().unwrap_or(0),
                    _ => 0,
                };
                Some((q, u.to_string()))
            })
            .max_by_key(|(q, _)| *q);
        if let Some((_, u)) = best {
            return Ok(direct(u, headers()));
        }
    }
    if let Some((_, u)) = defs.iter().find(|(f, u)| f == "mp4" && !u.contains("get_media") && u.starts_with("http")) {
        return Ok(direct(u.clone(), headers()));
    }
    Err(Error::other("Pornhub only offers this video as a stream, which StashDDL can't save yet"))
}

// ---- Patreon -------------------------------------------------------------------

/// A Patreon file link: its name, or an error once its signature has run out.
fn patreon_list(link: &str) -> Result<Vec<ExtFile>> {
    static T: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"token-time=(\d+)").unwrap());
    if let Some(t) = T.captures(link).and_then(|c| c[1].parse::<i64>().ok()) {
        if t < crate::db::now() {
            return Err(Error::other("the Patreon link has expired (Patreon's file links only work for a while)"));
        }
    }
    Ok(vec![one_file(link, patreon_name(link), None, Host::Patreon)])
}

/// `.../p/post/{post}/{hash}/{params}/1.png` -> `{hash}.png`; a real file
/// name (`.../Pack.zip`) is kept.
fn patreon_name(link: &str) -> String {
    let path = link.split(['?', '#']).next().unwrap_or(link);
    let segs: Vec<&str> = path.split('/').collect();
    let last = percent_decode(segs.last().copied().unwrap_or("file"));
    let (stem, ext) = last.rsplit_once('.').unwrap_or((&last, "bin"));
    if stem.bytes().all(|b| b.is_ascii_digit()) {
        if let Some(h) = segs.iter().rev().find(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
            return format!("{h}.{ext}");
        }
    }
    last.clone()
}

// ---- MediaFire ---------------------------------------------------------------

const MEDIAFIRE: &str = "https://www.mediafire.com/";

async fn mediafire_api(http: &Http, path: &str, query: &[(&str, String)]) -> Result<Value> {
    let v: Value = http
        .client()
        .get(format!("{MEDIAFIRE}api/1.4/{path}"))
        .query(query)
        .query(&[("response_format", "json")])
        .send()
        .await?
        .json()
        .await?;
    let r = &v["response"];
    if r["result"] == "Success" {
        return Ok(r.clone());
    }
    let code = r["error"]
        .as_i64()
        .or_else(|| r["error"].as_str().and_then(|s| s.parse().ok()));
    Err(match code {
        // Removed, or never existed.
        Some(105 | 110 | 112) => removed(Host::Mediafire),
        _ => Error::other(format!(
            "MediaFire: {}",
            r["message"].as_str().unwrap_or("no answer")
        )),
    })
}

fn mediafire_file(f: &Value) -> Option<ExtFile> {
    Some(ExtFile {
        url: format!("{MEDIAFIRE}file/{}", f["quickkey"].as_str()?),
        name: f["filename"].as_str()?.to_string(),
        size: f["size"]
            .as_i64()
            .or_else(|| f["size"].as_str().and_then(|s| s.parse().ok())),
        host: Host::Mediafire,
        // MediaFire's `hash` is the file's SHA-256.
        sha256: crate::external::sha256_hex(&f["hash"]),
        md5: None,
        uploaded: crate::external::date_value(&f["created_utc"])
            .or_else(|| crate::external::date_value(&f["created"])),
    })
}

async fn mediafire_list(http: &Http, link: &str) -> Result<Vec<ExtFile>> {
    let key = link
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default();
    if link.contains("/file/") {
        let r = mediafire_api(http, "file/get_info.php", &[("quick_key", key.to_string())]).await?;
        let mut info = r["file_info"].clone();
        info["quickkey"] = Value::String(key.to_string());
        return Ok(mediafire_file(&info).into_iter().collect());
    }
    let mut out = Vec::new();
    let mut folders = vec![(key.to_string(), 0u8)];
    while let Some((folder, depth)) = folders.pop() {
        for kind in ["files", "folders"] {
            for chunk in 1..=20 {
                let r = mediafire_api(
                    http,
                    "folder/get_content.php",
                    &[
                        ("folder_key", folder.clone()),
                        ("content_type", kind.to_string()),
                        ("chunk", chunk.to_string()),
                        ("chunk_size", "1000".to_string()),
                        ("filter", "public".to_string()),
                    ],
                )
                .await?;
                let content = &r["folder_content"];
                for item in content[kind].as_array().into_iter().flatten() {
                    if kind == "files" {
                        out.extend(mediafire_file(item));
                    } else if depth < MAX_DEPTH {
                        if let Some(k) = item["folderkey"].as_str() {
                            folders.push((k.to_string(), depth + 1));
                        }
                    }
                }
                if content["more_chunks"] != "yes" {
                    break;
                }
            }
        }
        if out.len() >= MAX_FILES {
            break;
        }
    }
    Ok(out)
}

/// The download button's address on a file's page (sometimes base64 in
/// `data-scrambled-url`).
fn mediafire_button(page: &str) -> Option<String> {
    static BTN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<a\b[^>]*\bid\s*=\s*["']downloadButton["'][^>]*>"#).unwrap()
    });
    let tag = BTN.find(page)?.as_str();
    if let Some(s) = attr(tag, "data-scrambled-url") {
        let s = s.trim_end_matches('=');
        let bytes = base64::engine::general_purpose::STANDARD_NO_PAD
            .decode(s)
            .ok()?;
        return String::from_utf8(bytes)
            .ok()
            .filter(|u| u.starts_with("http"));
    }
    attr(tag, "href").filter(|u| u.starts_with("http"))
}

async fn mediafire_source(http: &Http, link: &str) -> Result<Source> {
    let page = get_page(http, link, Host::Mediafire).await?;
    if page.contains("Something appears to be missing") {
        return Err(removed(Host::Mediafire));
    }
    let url = mediafire_button(&page).ok_or_else(|| {
        Error::other("MediaFire showed no download button (removed, or blocked for now)")
    })?;
    Ok(direct(url, vec![("User-Agent", BROWSER_UA.to_string())]))
}

// ---- Bunkr -------------------------------------------------------------------

const BUNKR: &str = "https://bunkr.cr/";
/// Bunkr's domains; one is often blocked or behind a bot check.
const BUNKR_HOSTS: [&str; 3] = ["bunkr.cr", "bunkr.site", "bunkr.ph"];

/// ("a" album | "f" file, id or slug, the file's id when listed from an album).
fn bunkr_parts(url: &str) -> Option<(&'static str, String, Option<String>)> {
    static B: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)bunkrr?\.[a-z]+/(a|f|v|d|i)/([A-Za-z0-9._-]+)(?:[^#]*#(\d+))?").unwrap()
    });
    let c = B.captures(url)?;
    let kind = if c[1].eq_ignore_ascii_case("a") {
        "a"
    } else {
        "f"
    };
    Some((
        kind,
        c[2].to_string(),
        c.get(3).map(|m| m.as_str().to_string()),
    ))
}

/// A page on whichever Bunkr domain answers.
async fn bunkr_page(http: &Http, path: &str) -> Result<String> {
    let mut last = Error::other("Bunkr didn't answer");
    for host in BUNKR_HOSTS {
        match get_page(http, &format!("https://{host}{path}"), Host::Bunkr).await {
            Ok(p) => return Ok(p),
            Err(e) if e.to_string().starts_with("removed") => return Err(e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The files of an album page (`window.albumFiles = [...]`, JavaScript
/// objects with unquoted keys).
fn bunkr_album_files(page: &str) -> Vec<ExtFile> {
    static KEYS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"([{,]\s*)(id|name|original|slug|type|extension|size|timestamp|thumbnail|cdnEndpoint)\s*:").unwrap()
    });
    static TRAILING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r",(\s*[\]}])").unwrap());
    let Some(start) = page.find("window.albumFiles") else {
        return Vec::new();
    };
    let rest = &page[start..];
    let (Some(open), Some(close)) = (rest.find('['), rest.find("];")) else {
        return Vec::new();
    };
    if close < open {
        return Vec::new();
    }
    let js = rest[open..=close].replace("\\'", "'");
    let json = KEYS.replace_all(&js, "$1\"$2\":");
    let json = TRAILING.replace_all(&json, "$1");
    let items: Vec<Value> = serde_json::from_str(&json).unwrap_or_default();
    items
        .iter()
        .filter_map(|f| {
            let slug = f["slug"].as_str()?;
            let id = f["id"]
                .as_i64()
                .map(|i| i.to_string())
                .or_else(|| f["id"].as_str().map(str::to_string));
            let name = f["original"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or(f["name"].as_str())?;
            Some(ExtFile {
                url: match id {
                    Some(id) => format!("{BUNKR}f/{slug}#{id}"),
                    None => format!("{BUNKR}f/{slug}"),
                },
                name: name.to_string(),
                size: f["size"]
                    .as_i64()
                    .or_else(|| f["size"].as_str().and_then(|s| s.parse().ok())),
                host: Host::Bunkr,
                sha256: None,
                md5: None,
                uploaded: None,
            })
        })
        .collect()
}

async fn bunkr_list(http: &Http, link: &str) -> Result<Vec<ExtFile>> {
    let (kind, id, _) = bunkr_parts(link).ok_or_else(|| Error::other("not a Bunkr link"))?;
    if kind == "a" {
        let page = bunkr_page(http, &format!("/a/{id}?advanced=1")).await?;
        let files = bunkr_album_files(&page);
        if files.is_empty() {
            return Err(Error::other("Bunkr: no files found in that album"));
        }
        return Ok(files);
    }
    let (src, name) = bunkr_source(http, link).await?;
    let size = src.size.map(|s| s as i64);
    Ok(vec![ExtFile {
        url: link.to_string(),
        name,
        size,
        host: Host::Bunkr,
        sha256: None,
        md5: None,
        uploaded: None,
    }])
}

/// The id Bunkr's download API takes, from a file's page.
fn bunkr_file_id(page: &str) -> Option<String> {
    static BTN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<a\b[^>]*class\s*=\s*["'][^"']*ic-download-01[^"']*["'][^>]*>"#).unwrap()
    });
    let href = attr(BTN.find(page)?.as_str(), "href")?;
    let id = href
        .split(['?', '#'])
        .next()?
        .trim_end_matches('/')
        .rsplit('/')
        .next()?;
    (!id.is_empty()).then(|| id.to_string())
}

/// A signed download URL and the file's name.
async fn bunkr_source(http: &Http, link: &str) -> Result<(Source, String)> {
    let (_, slug, id) = bunkr_parts(link).ok_or_else(|| Error::other("not a Bunkr link"))?;
    let mut name = None;
    let id = match id {
        Some(id) => id,
        None => {
            let page = bunkr_page(http, &format!("/f/{slug}")).await?;
            if page.contains("Server under maintenance") {
                return Err(Error::source_limit(
                    Some(1800),
                    "Bunkr's file server is under maintenance",
                ));
            }
            name = og_title(&page);
            bunkr_file_id(&page).ok_or_else(|| Error::other("Bunkr: no download on that page"))?
        }
    };
    let v: Value = http
        .client()
        .post("https://dl.bunkr.cr/api/_001_v2")
        .header(REFERER, "https://dl.bunkr.cr/")
        .header("Origin", "https://dl.bunkr.cr")
        .json(&serde_json::json!({ "id": id }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let (Some(server), Some(path)) = (v["mediafiles"].as_str(), v["path"].as_str()) else {
        return Err(removed(Host::Bunkr));
    };
    let origin = server.trim_end_matches('/');
    let origin = origin
        .find("://")
        .and_then(|i| origin[i + 3..].find('/').map(|j| &origin[..i + 3 + j]))
        .unwrap_or(origin);
    let name = v["original"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(name)
        .unwrap_or_else(|| path.rsplit('/').next().unwrap_or("bunkr").to_string());
    let sign: Value = http
        .client()
        .get("https://glb-apisign.cdn.cr/sign")
        .query(&[("path", path)])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let token = sign["token"]
        .as_str()
        .ok_or_else(|| Error::other("Bunkr didn't sign the download"))?;
    let ex = match &sign["ex"] {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    let url = format!(
        "{origin}{path}?token={}&ex={}&n={}",
        urlencoding::encode(token),
        urlencoding::encode(&ex),
        urlencoding::encode(&name)
    );
    Ok((direct(url, vec![("Referer", BUNKR.to_string())]), name))
}

// ---- KrakenFiles -------------------------------------------------------------

fn kraken_hash(link: &str) -> Option<String> {
    link.split("/view/")
        .nth(1)?
        .split('/')
        .next()
        .map(str::to_string)
}

async fn krakenfiles_list(http: &Http, link: &str) -> Result<Vec<ExtFile>> {
    let h = kraken_hash(link).ok_or_else(|| Error::other("not a KrakenFiles link"))?;
    let resp = http
        .client()
        .get(format!("https://krakenfiles.com/json/{h}"))
        .send()
        .await?;
    if resp.status().as_u16() == 404 {
        return Err(removed(Host::Krakenfiles));
    }
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    // An unknown id gives an empty list instead of the file.
    if !v["hash"]
        .as_str()
        .is_some_and(|x| x.eq_ignore_ascii_case(&h))
    {
        return Err(removed(Host::Krakenfiles));
    }
    let name = v["title"]
        .as_str()
        .ok_or_else(|| removed(Host::Krakenfiles))?;
    Ok(vec![ExtFile {
        url: link.to_string(),
        name: name.to_string(),
        size: v["size"]
            .as_i64()
            .or_else(|| v["size"].as_str().and_then(size_text)),
        host: Host::Krakenfiles,
        sha256: None,
        md5: None,
        uploaded: None,
    }])
}

/// The download form of a page: its address and fields.
fn kraken_form(page: &str) -> Option<(String, Vec<(String, String)>)> {
    static FORM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)(<form\b[^>]*>)(.*?)</form>"#).unwrap());
    static INPUT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<input\b[^>]*>").unwrap());
    for c in FORM.captures_iter(page) {
        let Some(action) = attr(&c[1], "action").filter(|a| a.contains("download/")) else {
            continue;
        };
        let fields = INPUT
            .find_iter(&c[2])
            .filter_map(|i| {
                Some((
                    attr(i.as_str(), "name")?,
                    attr(i.as_str(), "value").unwrap_or_default(),
                ))
            })
            .collect();
        let action = if action.starts_with("http") {
            action
        } else {
            format!("https://krakenfiles.com/{}", action.trim_start_matches('/'))
        };
        return Some((action, fields));
    }
    None
}

async fn krakenfiles_source(http: &Http, link: &str) -> Result<Source> {
    let h = kraken_hash(link).ok_or_else(|| Error::other("not a KrakenFiles link"))?;
    let page = get_page(http, link, Host::Krakenfiles).await?;
    let (action, fields) = kraken_form(&page)
        .ok_or_else(|| Error::other("KrakenFiles: no download form on that page"))?;
    let v: Value = http
        .client()
        .post(action)
        .header("hash", &h)
        .header(REFERER, link)
        .form(&fields)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let url = v["url"]
        .as_str()
        .filter(|u| u.starts_with("http"))
        .ok_or_else(|| Error::other("KrakenFiles gave no download link"))?;
    Ok(direct(url.to_string(), Vec::new()))
}

// ---- Workupload --------------------------------------------------------------

const WORKUPLOAD: &str = "https://workupload.com/";

/// ("file" | "archive", id).
fn workupload_parts(url: &str) -> Option<(&'static str, String)> {
    static W: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)workupload\.com/(file|start|report|archive)/([A-Za-z0-9]+)").unwrap()
    });
    let c = W.captures(url)?;
    let kind = if c[1].eq_ignore_ascii_case("archive") {
        "archive"
    } else {
        "file"
    };
    Some((kind, c[2].to_string()))
}

fn workupload_key(file_id: &str) -> String {
    format!("workupload:{file_id}")
}

/// Open a passworded Workupload page (a file's or an archive's) with the
/// first of `passwords` that works: the page that comes back, and that
/// password.
async fn workupload_unlock(
    c: &reqwest::Client,
    kind: &str,
    id: &str,
    page: &str,
    passwords: &[String],
) -> Result<(String, String)> {
    let url = format!("{WORKUPLOAD}{kind}/{id}");
    let marker = if kind == "archive" {
        "passwordprotected_archive"
    } else {
        "passwordprotected_file"
    };
    for pw in passwords {
        let back = match page_form(page, marker) {
            Some(form) => submit_password(c, &url, &form, "[password]", pw).await?,
            // How Workupload's own page sends it.
            None => {
                c.post(&url)
                    .form(&[
                        ("passwordprotected_file[password]", pw.as_str()),
                        ("passwordprotected_file[submit]", ""),
                        ("passwordprotected_file[key]", id),
                    ])
                    .header(REFERER, &url)
                    .send()
                    .await?
                    .text()
                    .await?
            }
        };
        let locked = |p: &str| {
            p.contains(&format!("{marker}_password")) || p.contains(&format!("name=\"{marker}"))
        };
        if locked(&back) {
            continue;
        }
        // Unlocked: the reply itself when it shows the file or the archive,
        // else the page as it is now.
        let shows = if kind == "archive" {
            !workupload_archive_files(&back).is_empty()
        } else {
            workupload_file_info(&back).0.is_some()
        };
        if shows {
            return Ok((back, pw.clone()));
        }
        let now = workupload_page(c, &url).await?;
        if !locked(&now) {
            return Ok((now, pw.clone()));
        }
    }
    Err(Error::other(if passwords.is_empty() {
        "this Workupload link has a password"
    } else {
        "this Workupload link has a password, and none of the post's passwords open it"
    }))
}

/// Workupload's bot check: numbers below `range` whose SHA-256 of
/// `puzzle` + the number is one of `find`, space-separated.
fn workupload_solve(puzzle: &str, range: u64, find: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let mut out = String::new();
    for i in 0..range {
        let h = hex::encode(Sha256::digest(format!("{puzzle}{i}").as_bytes()));
        if find.iter().any(|f| f.eq_ignore_ascii_case(&h)) {
            out.push_str(&i.to_string());
            out.push(' ');
        }
    }
    out
}

async fn workupload_page(c: &reqwest::Client, url: &str) -> Result<String> {
    for attempt in 0..2 {
        let resp = c.get(url).send().await?;
        let status = resp.status().as_u16();
        let page = resp.text().await.unwrap_or_default();
        if status == 404
            || status == 410
            || page.contains("img/404.jpg")
            || page.contains(">Whoops! 404")
            || page.contains("> Datei gesperrt")
        {
            return Err(removed(Host::Workupload));
        }
        if !page.contains("fa-shield-check") {
            return Ok(page);
        }
        if attempt == 1 {
            break;
        }
        let v: Value = c
            .get(format!("{WORKUPLOAD}puzzle"))
            .header("X-Requested-With", "XMLHttpRequest")
            .header(ACCEPT, "application/json, text/javascript, */*; q=0.01")
            .send()
            .await?
            .json()
            .await?;
        let d = &v["data"];
        let puzzle = d["puzzle"].as_str().unwrap_or_default().to_string();
        let range = d["range"].as_u64().unwrap_or(0).min(10_000_000);
        let find: Vec<String> = d["find"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str().map(str::to_string))
            .collect();
        let answer = tokio::task::spawn_blocking(move || workupload_solve(&puzzle, range, &find))
            .await
            .map_err(|e| Error::other(e.to_string()))?;
        if answer.is_empty() {
            break;
        }
        c.post(format!("{WORKUPLOAD}captcha"))
            .form(&[("captcha", answer)])
            .send()
            .await?;
    }
    Err(Error::source_limit(
        Some(600),
        "Workupload's bot check didn't let StashDDL through",
    ))
}

fn workupload_file_info(page: &str) -> (Option<String>, Option<i64>) {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<td>\s*(?:Dateiname|File ?name)\s*:\s*</td>\s*<td>([^<>"]*?)<"#).unwrap()
    });
    static INTRO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)class="intro">\s*<b>([^<>"]+)</b>"#).unwrap());
    static SIZE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<td>\s*(?:Dateigröße|File ?size)\s*:\s*</td>\s*<td>([^<>"]*?)<"#)
            .unwrap()
    });
    let name = NAME
        .captures(page)
        .or_else(|| INTRO.captures(page))
        .map(|c| html_unescape(c[1].trim()))
        .filter(|n| !n.is_empty());
    let size = SIZE.captures(page).and_then(|c| size_text(&c[1]));
    (name, size)
}

fn workupload_archive_files(page: &str) -> Vec<ExtFile> {
    static TABLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<table[^>]*>(.*?)</table>").unwrap());
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"/file/([A-Za-z0-9]+)"#).unwrap());
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)class="filename[^"]*?">\s*<p>([^<>"]+)<|class="filecontent"[^>]*data-content="([^"]+)"|class="vertical-middle td-overflow"><b>([^<]+)</b>"#).unwrap()
    });
    static SIZE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)class="filesize[^"]*?">([^<>"]+)<|class="vertical-middle text-right">\s*(\d+[^<]+)</td>"#).unwrap()
    });
    let mut out: Vec<ExtFile> = Vec::new();
    let Some(table) = TABLE.captures(page) else {
        return out;
    };
    for row in table[1].split("</tr>") {
        let Some(id) = LINK.captures(row) else {
            continue;
        };
        let url = format!("{WORKUPLOAD}file/{}", &id[1]);
        if out.iter().any(|f| f.url == url) {
            continue;
        }
        let name = NAME
            .captures(row)
            .and_then(|c| {
                c.get(1)
                    .or(c.get(2))
                    .or(c.get(3))
                    .map(|m| html_unescape(m.as_str().trim()))
            })
            .unwrap_or_else(|| id[1].to_string());
        let size = SIZE
            .captures(row)
            .and_then(|c| c.get(1).or(c.get(2)).and_then(|m| size_text(m.as_str())));
        out.push(ExtFile {
            url,
            name,
            size,
            host: Host::Workupload,
            sha256: None,
            md5: None,
            uploaded: None,
        });
    }
    out
}

async fn workupload_list(http: &Http, link: &str, passwords: &[String]) -> Result<Vec<ExtFile>> {
    let (kind, id) = workupload_parts(link).ok_or_else(|| Error::other("not a Workupload link"))?;
    let (c, _) = session(http)?;
    let mut page = workupload_page(&c, &format!("{WORKUPLOAD}{kind}/{id}")).await?;
    let mut opened_with = None;
    if page.contains("passwordprotected_") {
        let tries = candidates(http, &workupload_key(&id), passwords);
        let (p, pw) = workupload_unlock(&c, kind, &id, &page, &tries).await?;
        log::info!("Workupload {kind} {id}: opened with a password from the post");
        http.set_link_password(&workupload_key(&id), &pw);
        page = p;
        opened_with = Some(pw);
    }
    if kind == "archive" {
        let files = workupload_archive_files(&page);
        if files.is_empty() {
            return Err(Error::other("Workupload: no files found in that archive"));
        }
        // The archive's password opens its files too.
        if let Some(pw) = &opened_with {
            for f in &files {
                if let Some((_, fid)) = workupload_parts(&f.url) {
                    http.set_link_password(&workupload_key(&fid), pw);
                }
            }
        }
        return Ok(files);
    }
    let (name, size) = workupload_file_info(&page);
    Ok(vec![ExtFile {
        url: format!("{WORKUPLOAD}file/{id}"),
        name: name.unwrap_or(id),
        size,
        host: Host::Workupload,
        sha256: None,
        md5: None,
        uploaded: None,
    }])
}

async fn workupload_source(http: &Http, link: &str) -> Result<Source> {
    let (_, id) = workupload_parts(link).ok_or_else(|| Error::other("not a Workupload link"))?;
    let (c, _) = session(http)?;
    let file_url = format!("{WORKUPLOAD}file/{id}");
    let page = workupload_page(&c, &file_url).await?;
    if page.contains("passwordprotected_file") {
        let known: Vec<String> = http
            .link_password(&workupload_key(&id))
            .into_iter()
            .collect();
        workupload_unlock(&c, "file", &id, &page, &known).await?;
    }
    workupload_page(&c, &format!("{WORKUPLOAD}start/{id}")).await?;
    let v: Value = c
        .get(format!("{WORKUPLOAD}api/file/getDownloadServer/{id}"))
        .header("X-Requested-With", "XMLHttpRequest")
        .header(ACCEPT, "application/json, text/javascript, */*; q=0.01")
        .header(REFERER, &file_url)
        .send()
        .await?
        .json()
        .await?;
    let url = v["data"]["url"]
        .as_str()
        .filter(|u| u.starts_with("http"))
        .ok_or_else(|| Error::source_limit(Some(600), "Workupload gave no download server"))?;
    Ok(direct(
        url.to_string(),
        vec![
            ("Referer", file_url),
            ("User-Agent", BROWSER_UA.to_string()),
        ],
    ))
}

// ---- Catbox Cloud (Catbox Spaces) ------------------------------------------------

/// `https://<name>.catbox.cloud/view?aid=<pack>[#<file>]`: the space's
/// address (with a trailing slash), the pack, and one file of it (the
/// hash its content address is named by).
fn catboxcloud_parts(url: &str) -> Option<(String, String, Option<String>)> {
    static CC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^https?://((?:[a-z0-9-]+\.)+catbox\.cloud)/(?:view|passwordCheck)(?:\.php)?\?(?:[^#]*&)?aid=([a-z0-9]+)[^#]*(?:#([0-9a-f]{16,}))?").unwrap()
    });
    let c = CC.captures(url.trim())?;
    Some((
        format!("https://{}/", c[1].to_ascii_lowercase()),
        c[2].to_ascii_lowercase(),
        c.get(3).map(|f| f.as_str().to_ascii_lowercase()),
    ))
}

fn catboxcloud_key(base: &str, aid: &str) -> String {
    format!("catboxcloud:{base}{aid}")
}

/// The files a pack's page shows: their content address, the hash it's
/// named by, and the name the page gives.
fn catboxcloud_items(page: &str) -> Vec<(String, String, String)> {
    static ITEM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<a\b[^>]*href\s*=\s*['"](https?://[^'"]+/content/([0-9a-f]{16,})(\.[a-z0-9]{1,8})?(?:\?[^'"]*)?)['"][^>]*>(.*?)</a>"#).unwrap()
    });
    let mut out: Vec<(String, String, String)> = Vec::new();
    for c in ITEM.captures_iter(page) {
        let url = html_unescape(&c[1]);
        let hash = c[2].to_ascii_lowercase();
        if out.iter().any(|(_, h, _)| *h == hash) {
            continue;
        }
        let inner = &c[4];
        let name = attr(&c[0], "data-tippy-content")
            .or_else(|| {
                static TIP: LazyLock<Regex> = LazyLock::new(|| {
                    Regex::new(r#"(?is)<[^>]*\sdata-tippy-content\s*=[^>]*>"#).unwrap()
                });
                TIP.find(inner).and_then(|t| attr(t.as_str(), "data-tippy-content"))
            })
            .or_else(|| attr(&c[0], "data-caption"))
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("{hash}{}", c.get(3).map_or("", |e| e.as_str())));
        out.push((url, hash, name));
    }
    out
}

/// Whether a page asks for the pack's password.
fn catboxcloud_locked(page: &str) -> bool {
    page.contains("name=\"passphrase\"") || page.contains("name='passphrase'")
}

/// A pack's page, opened with the first of `passwords` that works when it
/// has one (the unlocked page shows once per password sent): the page and
/// the password that opened it.
async fn catboxcloud_open(
    c: &reqwest::Client,
    base: &str,
    aid: &str,
    passwords: &[String],
) -> Result<(String, Option<String>)> {
    let view = format!("{base}view?aid={aid}");
    let resp = c.get(&view).send().await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(removed(Host::CatboxCloud));
    }
    let page = resp.text().await?;
    if !catboxcloud_locked(&page) {
        return Ok((page, None));
    }
    for pw in passwords {
        let back = c
            .post(format!("{base}internal.passwordCheck.php"))
            .form(&[("passphrase", pw.as_str()), ("aid", aid)])
            .header(REFERER, format!("{base}passwordCheck?aid={aid}"))
            .send()
            .await?
            .text()
            .await?;
        if !catboxcloud_locked(&back) && !catboxcloud_items(&back).is_empty() {
            return Ok((back, Some(pw.clone())));
        }
    }
    Err(Error::other(if passwords.is_empty() {
        "this Catbox Cloud pack has a password"
    } else {
        "this Catbox Cloud pack has a password, and none of the post's passwords open it"
    }))
}

async fn catboxcloud_list(http: &Http, link: &str, passwords: &[String]) -> Result<Vec<ExtFile>> {
    let (base, aid, only) =
        catboxcloud_parts(link).ok_or_else(|| Error::other("not a Catbox Cloud pack link"))?;
    let key = catboxcloud_key(&base, &aid);
    let (c, _) = session(http)?;
    let (page, pw) = catboxcloud_open(&c, &base, &aid, &candidates(http, &key, passwords)).await?;
    if let Some(pw) = pw {
        log::info!("Catbox Cloud pack {aid}: opened with a password from the post");
        http.set_link_password(&key, &pw);
    }
    let files: Vec<ExtFile> = catboxcloud_items(&page)
        .into_iter()
        .filter(|(_, h, _)| only.as_ref().is_none_or(|o| o == h))
        .take(MAX_FILES)
        .map(|(_, hash, name)| ExtFile {
            url: format!("{base}view?aid={aid}#{hash}"),
            name,
            size: None,
            host: Host::CatboxCloud,
            sha256: None,
            md5: None,
            uploaded: None,
        })
        .collect();
    if files.is_empty() {
        return Err(Error::other("Catbox Cloud: no files found in that pack"));
    }
    Ok(files)
}

/// A fresh link to one file of a pack. The page's links are made for the
/// session (and address) that opened it, so the download goes out with
/// that session's cookie.
async fn catboxcloud_source(http: &Http, link: &str) -> Result<Source> {
    let (base, aid, file) =
        catboxcloud_parts(link).ok_or_else(|| Error::other("not a Catbox Cloud pack link"))?;
    let file = file.ok_or_else(|| Error::other("not a link to one file of a Catbox Cloud pack"))?;
    let (c, jar) = session(http)?;
    let known: Vec<String> = http
        .link_password(&catboxcloud_key(&base, &aid))
        .into_iter()
        .collect();
    let (page, _) = catboxcloud_open(&c, &base, &aid, &known).await?;
    let (url, _, _) = catboxcloud_items(&page)
        .into_iter()
        .find(|(_, h, _)| *h == file)
        .ok_or_else(|| removed(Host::CatboxCloud))?;
    let mut headers = vec![
        ("Referer", format!("{base}view?aid={aid}")),
        ("User-Agent", BROWSER_UA.to_string()),
    ];
    if let Some(cookie) = reqwest::Url::parse(&url)
        .ok()
        .and_then(|u| reqwest::cookie::CookieStore::cookies(&*jar, &u))
        .and_then(|v| v.to_str().ok().map(str::to_string))
    {
        headers.push(("Cookie", cookie));
    }
    Ok(direct(url, headers))
}

// ---- files.fm ----------------------------------------------------------------

const FILESFM: &str = "https://files.fm/";

/// The files of an upload (folder) page, and its subfolders' ids.
fn filesfm_items(page: &str) -> (Vec<ExtFile>, Vec<String>) {
    static ROW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?s)id="report_[^"]+".*?class="OrderID""#).unwrap());
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"class="full-file-name">([^<>"]+)<"#).unwrap());
    static EXT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"class="filename-extension"[^>]*>([^<>"]+)<"#).unwrap());
    static SIZE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"class="file_size">([^<>}"]*?)<"#).unwrap());
    static ID: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:\?|&|&amp;)i=([a-z0-9]+)|id="report_([a-z0-9]+)""#).unwrap()
    });
    static FOLDER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"files\.fm/u/([a-z0-9]+)").unwrap());
    let mut files: Vec<ExtFile> = Vec::new();
    for row in ROW.find_iter(page).map(|m| m.as_str()) {
        let Some(id) = ID
            .captures(row)
            .and_then(|c| c.get(1).or(c.get(2)).map(|m| m.as_str().to_string()))
        else {
            continue;
        };
        let mut name = NAME
            .captures(row)
            .map(|c| html_unescape(c[1].trim()))
            .unwrap_or_else(|| id.clone());
        if let Some(ext) = EXT.captures(row).map(|c| html_unescape(c[1].trim())) {
            if !ext.is_empty() && !name.to_lowercase().ends_with(&ext.to_lowercase()) {
                name.push_str(&ext);
            }
        }
        let url = format!("{FILESFM}f/{id}");
        if files.iter().any(|f| f.url == url) {
            continue;
        }
        files.push(ExtFile {
            url,
            name,
            size: SIZE.captures(row).and_then(|c| size_text(&c[1])),
            host: Host::FilesFm,
            sha256: None,
            md5: None,
            uploaded: None,
        });
    }
    let mut folders: Vec<String> = Vec::new();
    for c in FOLDER.captures_iter(page) {
        if !folders.contains(&c[1].to_string()) {
            folders.push(c[1].to_string());
        }
    }
    (files, folders)
}

fn filesfm_key(file_id: &str) -> String {
    format!("filesfm:{file_id}")
}

fn filesfm_listing(id: &str) -> String {
    format!("{FILESFM}u/{id}?view=gallery&items_only=true&index=0&count=10000")
}

async fn filesfm_get(c: &reqwest::Client, url: &str) -> Result<String> {
    let resp = c.get(url).send().await?;
    if matches!(resp.status().as_u16(), 404 | 410) {
        return Err(removed(Host::FilesFm));
    }
    Ok(resp.error_for_status()?.text().await?)
}

/// Open a passworded upload with the first of `passwords` its own password
/// form takes: the listing as it is then, and that password.
async fn filesfm_unlock(
    c: &reqwest::Client,
    upload: &str,
    passwords: &[String],
) -> Result<(String, String)> {
    let page_url = format!("{FILESFM}u/{upload}");
    let page = filesfm_get(c, &page_url).await?;
    let form = page_form(&page, "upl_passw");
    for pw in passwords {
        match &form {
            Some(f) => {
                submit_password(c, &page_url, f, "upl_passw", pw).await?;
            }
            None => {
                c.post(&page_url)
                    .form(&[("upl_passw", pw.as_str())])
                    .header(REFERER, &page_url)
                    .send()
                    .await?;
            }
        }
        let listing = filesfm_get(c, &filesfm_listing(upload)).await?;
        if !listing.contains("upl_passw") {
            return Ok((listing, pw.clone()));
        }
    }
    Err(Error::other(if passwords.is_empty() {
        "this files.fm link has a password"
    } else {
        "this files.fm link has a password, and none of the post's passwords open it"
    }))
}

/// A file's download: `down.php`, with the session that opened its upload
/// when the upload has a password.
async fn filesfm_source(http: &Http, link: &str) -> Result<Source> {
    let id = link.rsplit('/').next().unwrap_or_default();
    let url = format!("{FILESFM}down.php?i={id}");
    let Some(saved) = http.link_password(&filesfm_key(id)) else {
        return Ok(direct(url, Vec::new()));
    };
    let (upload, pw) = saved.split_once('\n').unwrap_or(("", saved.as_str()));
    let (c, jar) = session(http)?;
    filesfm_unlock(&c, upload, &[pw.to_string()]).await?;
    use reqwest::cookie::CookieStore;
    let mut headers = vec![("User-Agent", BROWSER_UA.to_string())];
    if let Some(cookies) = reqwest::Url::parse(&url)
        .ok()
        .and_then(|u| jar.cookies(&u))
        .and_then(|v| v.to_str().ok().map(str::to_string))
    {
        headers.push(("Cookie", cookies));
    }
    Ok(direct(url, headers))
}

async fn filesfm_list(http: &Http, link: &str, passwords: &[String]) -> Result<Vec<ExtFile>> {
    let Some(root) = link
        .strip_prefix(&format!("{FILESFM}u/"))
        .map(str::to_string)
    else {
        // One file: its name and size come from the download itself.
        let src = source(http, Host::FilesFm, link).await?;
        let resp = src
            .request(http, 0)
            .header(reqwest::header::RANGE, "bytes=0-0")
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(removed(Host::FilesFm));
        }
        let name = resp
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(crate::external::disposition_name)
            .unwrap_or_else(|| link.rsplit('/').next().unwrap_or("file").to_string());
        let size = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit('/').next())
            .and_then(|n| n.trim().parse().ok());
        return Ok(vec![ExtFile {
            url: link.to_string(),
            name,
            size,
            host: Host::FilesFm,
            sha256: None,
            md5: None,
            uploaded: None,
        }]);
    };
    let mut out: Vec<ExtFile> = Vec::new();
    let mut seen = vec![root.clone()];
    let mut queue = vec![(root.clone(), 0u8)];
    let (c, _) = session(http)?;
    // The password that opened the upload (subfolders take it too).
    let mut opened_with: Option<String> = None;
    let saved_key = format!("filesfm-upload:{root}");
    while let Some((id, depth)) = queue.pop() {
        let mut page = filesfm_get(&c, &filesfm_listing(&id)).await?;
        if page.contains("upl_passw") {
            let tries = match &opened_with {
                Some(pw) => vec![pw.clone()],
                None => candidates(http, &saved_key, passwords),
            };
            match filesfm_unlock(&c, &id, &tries).await {
                Ok((listing, pw)) => {
                    if opened_with.is_none() {
                        log::info!("files.fm upload {id}: opened with a password from the post");
                        http.set_link_password(&saved_key, &pw);
                    }
                    page = listing;
                    opened_with = Some(pw);
                }
                Err(e) if depth == 0 => return Err(e),
                Err(_) => continue,
            }
        }
        if [
            "This link does not contain any files",
            "These files are deleted by the owner",
            "The expiry date of these files is over",
            "class=\"deleted_wrapper\"",
        ]
        .iter()
        .any(|s| page.contains(s))
        {
            if out.is_empty() && depth == 0 {
                return Err(removed(Host::FilesFm));
            }
            continue;
        }
        let (files, folders) = filesfm_items(&page);
        for f in files {
            if !out.iter().any(|o| o.url == f.url) {
                // Downloads open the upload again with its password.
                if let Some(pw) = &opened_with {
                    let fid = f.url.rsplit('/').next().unwrap_or_default();
                    http.set_link_password(&filesfm_key(fid), &format!("{id}\n{pw}"));
                }
                out.push(f);
            }
        }
        if depth < MAX_DEPTH {
            for f in folders {
                if !seen.contains(&f) {
                    seen.push(f.clone());
                    queue.push((f, depth + 1));
                }
            }
        }
        if out.len() >= MAX_FILES {
            break;
        }
    }
    Ok(out)
}

// ---- OneDrive ----------------------------------------------------------------

const ONEDRIVE_API: &str = "https://my.microsoftpersonalcontent.com/_api/v2.0/shares/";

/// The token OneDrive's own web page uses for anonymous visitors.
static ONEDRIVE_TOKEN: std::sync::Mutex<Option<(String, i64)>> = std::sync::Mutex::new(None);

async fn onedrive_token(http: &Http, fresh: bool) -> Result<String> {
    let now = crate::db::now();
    if !fresh {
        if let Some((t, until)) = ONEDRIVE_TOKEN.lock().unwrap().clone() {
            if until > now {
                return Ok(t);
            }
        }
    }
    let v: Value = http
        .client()
        .post("https://api-badgerp.svc.ms/v1.0/token")
        .header("AppId", "1141147648")
        .json(&serde_json::json!({ "appId": "5cbed6ac-a083-4e14-b191-b4ba07653de2" }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let t = v["token"]
        .as_str()
        .ok_or_else(|| Error::other("OneDrive gave no access token"))?
        .to_string();
    *ONEDRIVE_TOKEN.lock().unwrap() = Some((t.clone(), now + 20 * 3600));
    Ok(t)
}

/// The share id OneDrive's API takes for a share link: `u!` and the link
/// in base64url (or the `redeem` value the link already carries).
fn onedrive_share(link: &str) -> String {
    let share = link.split('#').next().unwrap_or(link);
    let redeem = share
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("redeem="))
        .map(|r| {
            urlencoding::decode(r)
                .map(|d| d.into_owned())
                .unwrap_or_else(|_| r.to_string())
        });
    let id =
        redeem.unwrap_or_else(|| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(share));
    format!("u!{id}")
}

/// One item of a share (`path` after the share id), retrying once with a
/// new token.
async fn onedrive_get(http: &Http, url: &str) -> Result<Value> {
    let mut fresh = false;
    loop {
        let token = onedrive_token(http, fresh).await?;
        let resp = http
            .client()
            .get(url)
            .header("Authorization", format!("Badger {token}"))
            .header("Prefer", "autoredeem")
            .send()
            .await?;
        let status = resp.status().as_u16();
        if status == 401 && !fresh {
            fresh = true;
            continue;
        }
        if status == 404 || status == 410 {
            return Err(removed(Host::OneDrive));
        }
        if status == 403 {
            return Err(Error::other("this OneDrive link isn't shared publicly"));
        }
        if status == 429 {
            return Err(Error::source_limit(
                Some(120),
                "OneDrive is limiting requests",
            ));
        }
        if !(200..300).contains(&status) {
            return Err(Error::Api {
                site: "OneDrive".into(),
                status,
                message: resp.text().await.unwrap_or_default(),
            });
        }
        return Ok(resp.json().await?);
    }
}

fn onedrive_file(link: &str, item: &Value, root_is_file: bool) -> Option<ExtFile> {
    item.get("file")?;
    let share = link.split('#').next().unwrap_or(link);
    Some(ExtFile {
        url: if root_is_file {
            share.to_string()
        } else {
            format!("{share}#{}", item["id"].as_str()?)
        },
        name: item["name"].as_str()?.to_string(),
        size: item["size"].as_i64(),
        host: Host::OneDrive,
        sha256: crate::external::sha256_hex(&item["file"]["hashes"]["sha256Hash"]),
        md5: None,
        uploaded: crate::external::date_value(&item["createdDateTime"]),
    })
}

async fn onedrive_list(http: &Http, link: &str) -> Result<Vec<ExtFile>> {
    let base = format!("{ONEDRIVE_API}{}", onedrive_share(link));
    let root = onedrive_get(http, &format!("{base}/driveitem")).await?;
    if root.get("folder").is_none() {
        return Ok(onedrive_file(link, &root, true).into_iter().collect());
    }
    let mut out = Vec::new();
    let mut folders = vec![(format!("{base}/driveitem/children"), 0u8)];
    while let Some((first, depth)) = folders.pop() {
        let mut next = Some(first);
        let mut pages = 0;
        while let Some(url) = next.take() {
            let v = onedrive_get(http, &url).await?;
            for item in v["value"].as_array().into_iter().flatten() {
                if item.get("folder").is_some() {
                    if depth < MAX_DEPTH {
                        if let Some(id) = item["id"].as_str() {
                            folders.push((format!("{base}/items/{id}/children"), depth + 1));
                        }
                    }
                } else {
                    out.extend(onedrive_file(link, item, false));
                }
            }
            pages += 1;
            if pages < 50 {
                next = v["@odata.nextLink"].as_str().map(str::to_string);
            }
        }
        if out.len() >= MAX_FILES {
            break;
        }
    }
    Ok(out)
}

async fn onedrive_source(http: &Http, link: &str) -> Result<Source> {
    let base = format!("{ONEDRIVE_API}{}", onedrive_share(link));
    let url = match link.split_once('#') {
        Some((_, id)) if !id.is_empty() => format!("{base}/items/{id}"),
        _ => format!("{base}/driveitem"),
    };
    let item = onedrive_get(http, &url).await?;
    let dl = item["@content.downloadUrl"]
        .as_str()
        .ok_or_else(|| Error::other("OneDrive gave no download link"))?;
    let mut src = direct(dl.to_string(), Vec::new());
    src.size = item["size"].as_u64();
    Ok(src)
}

#[cfg(test)]
mod tests {

    #[test]
    fn catboxcloud_links_and_packs() {
        let link = "https://MantisX.catbox.cloud/view?aid=z1yjqz5xrf0t";
        assert_eq!(crate::external::detect(link), Some(Host::CatboxCloud));
        assert_eq!(
            canonical(Host::CatboxCloud, link).as_deref(),
            Some("https://mantisx.catbox.cloud/view?aid=z1yjqz5xrf0t")
        );
        assert_eq!(
            canonical(Host::CatboxCloud, "https://a.catbox.cloud/passwordCheck?aid=abc").as_deref(),
            Some("https://a.catbox.cloud/view?aid=abc")
        );
        assert_eq!(canonical(Host::CatboxCloud, "https://a.catbox.cloud/viewFree"), None);
        let page = "<div><a href='https://m.catbox.cloud/content/ab1ba19ccd8faa013c9f3059.mp4?md5=AC&amp;expires=1'  data-fancybox='gallery'><video preload='metadata' data-tippy-content='Hinaween-FullA.mp4' src='x' controls></video></a><a href='https://m.catbox.cloud/content/e45cc50dc733ac038623304b.png?md5=jf&expires=1'><img src='https://m.catbox.cloud/content/thumbs/t_e45c.jpg'></a></div>";
        let items = catboxcloud_items(page);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].1, "ab1ba19ccd8faa013c9f3059");
        assert_eq!(items[0].2, "Hinaween-FullA.mp4");
        assert!(items[0].0.ends_with("md5=AC&expires=1"));
        assert_eq!(items[1].2, "e45cc50dc733ac038623304b.png");
        assert!(!catboxcloud_locked(page));
        assert!(catboxcloud_locked("<input class=\"stylized\" id=\"passphrase\" type=\"password\" name=\"passphrase\">"));
        let pw = crate::passwords::find(
            Some("<div><a href=\"https://m.catbox.cloud/view?aid=z\">Catbox</a><br><br><em>Password : AlmostInTime</em></div>"),
            "",
            &[],
        );
        assert_eq!(pw, vec!["AlmostInTime".to_string()]);
    }

    use super::*;

    #[test]
    fn links() {
        let c = |h, u| canonical(h, u);
        assert_eq!(
            c(
                Host::Mediafire,
                "https://www.mediafire.com/file/AbC123xyz/Some_File.zip/file"
            )
            .as_deref(),
            Some("https://www.mediafire.com/file/abc123xyz")
        );
        assert_eq!(
            c(
                Host::Mediafire,
                "https://www.mediafire.com/folder/k3y9abcdefg12/Stuff"
            )
            .as_deref(),
            Some("https://www.mediafire.com/folder/k3y9abcdefg12")
        );
        assert_eq!(
            c(Host::Mediafire, "http://mediafire.com/?abcdef12345").as_deref(),
            Some("https://www.mediafire.com/file/abcdef12345")
        );
        assert_eq!(
            c(Host::Mediafire, "https://www.mediafire.com/upgrade/"),
            None
        );
        assert_eq!(
            c(Host::Bunkr, "https://bunkr.si/a/AbCdEf12").as_deref(),
            Some("https://bunkr.cr/a/AbCdEf12")
        );
        assert_eq!(
            c(Host::Bunkr, "https://bunkrr.su/v/my-video-AbC123.mp4").as_deref(),
            Some("https://bunkr.cr/f/my-video-AbC123.mp4")
        );
        assert_eq!(
            c(
                Host::Krakenfiles,
                "https://krakenfiles.com/view/ab12cd34/file.html"
            )
            .as_deref(),
            Some("https://krakenfiles.com/view/ab12cd34/file.html")
        );
        assert_eq!(
            c(Host::Workupload, "https://workupload.com/start/AbCd1234").as_deref(),
            Some("https://workupload.com/file/AbCd1234")
        );
        assert_eq!(
            c(Host::Workupload, "https://workupload.com/archive/XyZ98765").as_deref(),
            Some("https://workupload.com/archive/XyZ98765")
        );
        assert_eq!(
            c(Host::FilesFm, "https://files.fm/u/abc123def").as_deref(),
            Some("https://files.fm/u/abc123def")
        );
        assert_eq!(
            c(Host::FilesFm, "https://files.fm/down.php?i=zz99&n=a.zip").as_deref(),
            Some("https://files.fm/f/zz99")
        );
        assert_eq!(
            c(
                Host::OneDrive,
                "https://1drv.ms/f/s!AtOM4nXMml6LhVtwL9LELS4JOEN7?e=294Cws"
            )
            .as_deref(),
            Some("https://1drv.ms/f/s!AtOM4nXMml6LhVtwL9LELS4JOEN7?e=294Cws")
        );
        assert_eq!(c(Host::OneDrive, "https://onedrive.live.com/about/"), None);
    }

    #[test]
    fn sizes() {
        assert_eq!(size_text("512 B"), Some(512));
        assert_eq!(size_text("1.5 KB"), Some(1536));
        assert_eq!(size_text("2,5 MB"), Some(2_621_440));
        assert_eq!(size_text(" 1 GB "), Some(1_073_741_824));
        assert_eq!(size_text("big"), None);
    }

    #[test]
    fn mediafire_download_button() {
        let page = r#"<a class="input popsok" aria-label="Download file" href="https://download1234.mediafire.com/abc/def/a%20b.zip" id="downloadButton" rel="nofollow">"#;
        assert_eq!(
            mediafire_button(page).as_deref(),
            Some("https://download1234.mediafire.com/abc/def/a%20b.zip")
        );
        let url = "https://download9.mediafire.com/x/y.zip";
        let scrambled = base64::engine::general_purpose::STANDARD.encode(url);
        let page = format!(
            r#"<a id="downloadButton" href="javascript:void(0)" data-scrambled-url="{scrambled}">"#
        );
        assert_eq!(mediafire_button(&page).as_deref(), Some(url));
    }

    #[test]
    fn bunkr_album() {
        let page = r#"<script>window.albumFiles = [
            { id: 111, name: "a-AbC.mp4", original: "Part 1.mp4", slug: "a-AbC.mp4", type: "video/mp4", extension: ".mp4", size: 1048576, timestamp: "12:30:00 01/02/2025", thumbnail: "https://x/t.png", cdnEndpoint: "/f/a-AbC.mp4" },
            { id: 222, name: "b-Xy.jpg", original: "", slug: "b-Xy", type: "image/jpeg", extension: ".jpg", size: 2048, timestamp: "12:31:00 01/02/2025", thumbnail: "https://x/u.png", cdnEndpoint: "/f/b-Xy" },
        ];</script>"#;
        let files = bunkr_album_files(page);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].url, "https://bunkr.cr/f/a-AbC.mp4#111");
        assert_eq!(
            (files[0].name.as_str(), files[0].size),
            ("Part 1.mp4", Some(1048576))
        );
        assert_eq!(files[1].name, "b-Xy.jpg");
        assert_eq!(
            bunkr_parts(&files[0].url),
            Some(("f", "a-AbC.mp4".to_string(), Some("111".to_string())))
        );
        let page = r#"<a class="btn btn-main ic-download-01" href="https://get.bunkrr.su/file/31415">Download</a>"#;
        assert_eq!(bunkr_file_id(page).as_deref(), Some("31415"));
    }

    #[test]
    fn kraken_download_form() {
        let page = r#"<form id="dl-form" action="/download/ab12cd34" method="post">
            <input type="hidden" id="dl-token" name="token" value="t0k3n">
            <button type="submit">Download</button></form>"#;
        let (action, fields) = kraken_form(page).unwrap();
        assert_eq!(action, "https://krakenfiles.com/download/ab12cd34");
        assert_eq!(fields, vec![("token".to_string(), "t0k3n".to_string())]);
    }

    #[test]
    fn workupload_pages() {
        // The bot check: indices whose sha256(puzzle + i) is wanted.
        use sha2::{Digest, Sha256};
        let want: Vec<String> = [3u64, 17]
            .iter()
            .map(|i| hex::encode(Sha256::digest(format!("pz{i}").as_bytes())))
            .collect();
        assert_eq!(workupload_solve("pz", 100, &want), "3 17 ");
        let page = r#"<table><tr><td>Dateiname:</td><td>clip &amp; more.mp4</td></tr>
            <tr><td>Dateigröße:</td><td>12.5 MB</td></tr></table>"#;
        assert_eq!(
            workupload_file_info(page),
            (Some("clip & more.mp4".to_string()), Some(13_107_200))
        );
        let archive = r#"<table class="x"><tr><td class="filename"><p>a.zip</p></td><td class="filesize">1 KB</td><td><a href="/file/AAA111">x</a></td></tr>
            <tr><td class="filename"><p>b.zip</p></td><td class="filesize">2 KB</td><td><a href="/file/BBB222">x</a></td></tr></table>"#;
        let files = workupload_archive_files(archive);
        assert_eq!(files.len(), 2);
        assert_eq!(files[1].url, "https://workupload.com/file/BBB222");
        assert_eq!(
            (files[1].name.as_str(), files[1].size),
            ("b.zip", Some(2048))
        );
    }

    #[test]
    fn password_forms() {
        // Workupload's archive form (as JDownloader fills it).
        let page = r#"<form name="passwordprotected_archive" method="post">
            <input type="password" id="passwordprotected_archive_password" name="passwordprotected_archive[password]" required>
            <button type="submit" id="passwordprotected_archive_submit" name="passwordprotected_archive[submit]">OK</button>
            <input type="hidden" id="passwordprotected_archive__token" name="passwordprotected_archive[_token]" value="tok123">
            </form>"#;
        let f = page_form(page, "passwordprotected_archive").unwrap();
        assert!(f.post);
        assert_eq!(f.action, None);
        assert_eq!(
            f.fields,
            vec![
                (
                    "passwordprotected_archive[password]".to_string(),
                    String::new()
                ),
                (
                    "passwordprotected_archive[submit]".to_string(),
                    String::new()
                ),
                (
                    "passwordprotected_archive[_token]".to_string(),
                    "tok123".to_string()
                ),
            ]
        );
        // A files.fm-style form: its own address and hidden fields are kept.
        let page = r#"<form action="/u/abc123?pw=1" method="POST"><input type="hidden" name="upl_hash" value="abc123">
            <input type="password" name="upl_passw"><input type="checkbox" name="remember"></form>"#;
        let f = page_form(page, "upl_passw").unwrap();
        assert_eq!(f.action.as_deref(), Some("/u/abc123?pw=1"));
        assert_eq!(f.fields.len(), 2, "unchecked boxes aren't sent");
        assert!(page_form(page, "nothing_like_this").is_none());
    }

    #[test]
    fn filesfm_folder() {
        let page = r#"<div id="report_abc1" class="item file"><a href="/down.php?i=abc1&n=Part1"></a>
            <div class="full-file-name">Part1</div><span class="filename-extension">.zip</span>
            <div class="file_size">1.0 MB</div><span class="OrderID"></span></div>
            <a href="https://files.fm/u/sub999">Subfolder</a>"#;
        let (files, folders) = filesfm_items(page);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].url, "https://files.fm/f/abc1");
        assert_eq!(
            (files[0].name.as_str(), files[0].size),
            ("Part1.zip", Some(1_048_576))
        );
        assert_eq!(folders, vec!["sub999".to_string()]);
    }

    #[test]
    fn onedrive_share_ids() {
        // As Microsoft documents it: base64url of the link, no padding.
        assert_eq!(
            onedrive_share("https://1drv.ms/f/s!Abc?e=1"),
            format!(
                "u!{}",
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .encode("https://1drv.ms/f/s!Abc?e=1")
            )
        );
        assert_eq!(
            onedrive_share("https://onedrive.live.com/?redeem=aHR0cHM6Ly8xZHJ2Lm1zL2Y&id=X#item1"),
            "u!aHR0cHM6Ly8xZHJ2Lm1zL2Y"
        );
    }
}

#[cfg(test)]
mod new_host_tests {
    use super::*;
    use crate::external::{canonical, detect, find_links};

    #[test]
    fn links_of_the_new_hosts() {
        assert_eq!(canonical("https://webmshare.com/AZj1d").as_deref(), Some("https://webmshare.com/AZj1d"));
        assert_eq!(canonical("https://s1.webmshare.com/AZj1d.webm").as_deref(), Some("https://webmshare.com/AZj1d"));
        assert_eq!(canonical("https://webmshare.com/upload"), None);
        assert_eq!(canonical("https://pixhost.to/gallery/hq65i").as_deref(), Some("https://pixhost.to/gallery/hq65i"));
        assert_eq!(
            canonical("https://pixhost.to/show/6575/706379292_grace-1.png").as_deref(),
            Some("https://pixhost.to/show/6575/706379292_grace-1.png")
        );
        assert_eq!(
            canonical("https://img100.pixhost.to/images/6575/706379292_grace-1.png").as_deref(),
            Some("https://pixhost.to/show/6575/706379292_grace-1.png")
        );
        assert_eq!(pixhost_name("6575/706379292_grace-1.png"), "grace-1.png");
        assert_eq!(
            canonical("https://www.pornhub.com/view_video.php?viewkey=ph5f1234abcd&pkey=1").as_deref(),
            Some("https://www.pornhub.com/view_video.php?viewkey=ph5f1234abcd")
        );
        assert_eq!(detect("https://www.pornhub.com/model/someone"), None);
        assert_eq!(detect("https://www.pornhub.com/embed/ph5f1234abcd"), Some(Host::Pornhub));
    }

    #[test]
    fn pixhost_gallery_and_picture() {
        let page = r#"<a href="https://pixhost.to/show/6575/706379292_grace-1.png" class="link"><img src="https://t100.pixhost.to/thumbs/6575/706379292_grace-1.png"></a>
            <a href="https://pixhost.to/show/6575/706379293_grace%202.jpg"><img src="x"></a>
            <a href="https://pixhost.to/show/6575/706379292_grace-1.png">again</a>"#;
        assert_eq!(pixhost_gallery(page), vec!["6575/706379292_grace-1.png", "6575/706379293_grace%202.jpg"]);
        assert_eq!(pixhost_name("6575/706379293_grace%202.jpg"), "grace 2.jpg");
        let show = r#"<img id="image" class="image-img" src="https://img100.pixhost.to/images/6575/706379292_grace-1.png" alt="grace-1.png">"#;
        assert_eq!(pixhost_image(show).as_deref(), Some("https://img100.pixhost.to/images/6575/706379292_grace-1.png"));
    }

    #[test]
    fn webmshare_and_pornhub_pages() {
        let page = r#"<meta property="og:title" content="Funny clip"><meta property="og:video" content="https://s1.webmshare.com/AZj1d.webm">"#;
        assert_eq!(webmshare_video(page).as_deref(), Some("https://s1.webmshare.com/AZj1d.webm"));
        assert_eq!(title_name("A: b/c", "webm").as_deref(), Some("A b c.webm"));
        let ph = r#"var flashvars_123 = {"video_title":"My \u00e9 video","mediaDefinitions":[{"defaultQuality":false,"format":"hls","videoUrl":"https:\/\/ev-h.phncdn.com\/hls\/x.m3u8","quality":"720"},{"defaultQuality":false,"format":"mp4","videoUrl":"https:\/\/www.pornhub.com\/video\/get_media?s=abc&v=ph1","quality":[],"remote":true}]};"#;
        let (title, defs) = pornhub_media(ph);
        assert_eq!(title.as_deref(), Some("My é video"));
        assert_eq!(defs.len(), 2);
        assert_eq!(defs[1], ("mp4".to_string(), "https://www.pornhub.com/video/get_media?s=abc&v=ph1".to_string()));
    }

    #[test]
    fn patreon_links() {
        let img = "https://c10.patreonusercontent.com/4/patreon-media/p/post/72066683/524bf24c954e4caeac90bb2883d695a6/eyJhIjoxLCJ3Ijo4MjB9/1.png?token-hash=3MX6&amp;token-time=1790121600";
        let c = canonical(img).unwrap();
        assert!(c.ends_with("token-time=1790121600") && !c.contains("&amp;"));
        assert_eq!(patreon_name(&c), "524bf24c954e4caeac90bb2883d695a6.png");
        // Expired.
        assert!(patreon_list(&c).is_err());
        let fresh = c.replace("1790121600", "4102444800");
        assert_eq!(patreon_list(&fresh).unwrap().len(), 1);
        // A picture shown in the text isn't taken (the site keeps it), a linked file is.
        let html = format!(r#"<figure><img src="{img}"></figure><a href="https://c10.patreonusercontent.com/4/patreon-media/p/post/1/abc/x/Pack.zip?token-hash=z&token-time=4102444800">pack</a>"#);
        let links = find_links(&html, "");
        assert_eq!(links.len(), 1, "{links:?}");
        assert!(links[0].contains("Pack.zip"));
        assert_eq!(patreon_name(&links[0]), "Pack.zip");
    }
}

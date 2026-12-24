//! `stashddl://` links: open a post or creator in the app from outside it,
//! and the small link files written into download folders that use them.
//!
//! - `stashddl://post/{site}/{service}/{creator_id}/{post_id}`
//! - `stashddl://creator/{site}/{service}/{creator_id}`
//!
//! The scheme is registered by the installers and again at every start (so
//! the portable exe works too). A link opened while the app runs is handed to
//! the running instance by the single-instance plugin.

use std::path::Path;

use parking_lot::Mutex;
use tauri::{Emitter, Manager};

use crate::core::Rt;
use crate::sites::SiteId;

pub const SCHEME: &str = "stashddl";

/// A route opened before the window was ready to listen, kept for it to take.
#[derive(Default)]
pub struct Pending(pub Mutex<Option<String>>);

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

pub fn post_link(site: SiteId, service: &str, creator_id: &str, post_id: &str) -> String {
    format!(
        "{SCHEME}://post/{}/{}/{}/{}",
        site.as_str(),
        enc(service),
        enc(creator_id),
        enc(post_id)
    )
}

pub fn creator_link(site: SiteId, service: &str, creator_id: &str) -> String {
    format!(
        "{SCHEME}://creator/{}/{}/{}",
        site.as_str(),
        enc(service),
        enc(creator_id)
    )
}

/// Decode either the current share link or a legacy StashDDL link. A share link
/// carries only the page identity and does not require a site lookup.
pub fn target(url: &str) -> Option<crate::links::OpenTarget> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("argonaut") && !scheme.eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let rest = rest.trim_start_matches('/').split(['?', '#']).next()?.trim_end_matches('/');
    let parts: Vec<String> = rest
        .split('/')
        .map(|p| urlencoding::decode(p).map(|c| c.into_owned()).ok())
        .collect::<Option<_>>()?;
    let kind = parts.first()?.as_str();
    if !matches!((kind, parts.len()), ("post", 5) | ("creator", 4))
        || parts[1..].iter().any(|p| p.is_empty() || p.chars().any(char::is_control))
    {
        return None;
    }
    Some(crate::links::OpenTarget {
        site: SiteId::parse(&parts[1]).ok()?,
        service: parts[2].clone(),
        creator_id: parts[3].clone(),
        post_id: parts.get(4).cloned(),
    })
}

/// The app route (React Router path) for either app link scheme.
pub fn route(url: &str) -> Option<String> {
    let t = target(url)?;
    let identity = format!("{}/{}/{}", t.site.as_str(), enc(&t.service), enc(&t.creator_id));
    Some(match t.post_id {
        Some(post) => format!("/p/{identity}/{}", enc(&post)),
        None => format!("/c/{identity}"),
    })
}

// ---- the http stand-in ---------------------------------------------------------

/// The fixed loopback port of the http stand-in for `stashddl://` links,
/// for programs that won't take a custom scheme (Hydrus, if it refuses
/// one). Fixed, so links stored elsewhere keep working after a restart.
pub const HTTP_PORT: u16 = 47264;
/// Settings key: the stand-in was needed once, so it's served from then on.
const HTTP_LINKS_KEY: &str = "http_app_links";

/// `http://127.0.0.1:<port>/open/post/…` for a `stashddl://post/…` link.
pub fn http_link(link: &str) -> Option<String> {
    let rest = link.strip_prefix(&format!("{SCHEME}://"))?;
    Some(format!("http://127.0.0.1:{HTTP_PORT}/open/{rest}"))
}

/// The app route for a stand-in link's path (`/open/post/…`).
fn http_route(path: &str) -> Option<String> {
    route(&format!("{SCHEME}://{}", path.strip_prefix("/open/")?))
}

/// Serve the stand-in links from now on (and at later starts).
pub fn want_http_links(app: &tauri::AppHandle<Rt>, db: &crate::db::Db) {
    if db.get_setting(HTTP_LINKS_KEY).ok().flatten().is_none() {
        let _ = db.set_setting(HTTP_LINKS_KEY, "1");
    }
    serve_http_links(app.clone());
}

/// At start: serve the stand-in links if they were ever handed out.
pub fn start(app: &tauri::AppHandle<Rt>, db: &crate::db::Db) {
    if db.get_setting(HTTP_LINKS_KEY).ok().flatten().is_some() {
        serve_http_links(app.clone());
    }
}

fn serve_http_links(app: tauri::AppHandle<Rt>) {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", HTTP_PORT)).await {
            Ok(l) => l,
            Err(e) => {
                log::warn!("app links: port {HTTP_PORT} is taken ({e}); http app links won't open");
                return;
            }
        };
        log::info!("app links on http://127.0.0.1:{HTTP_PORT}/open/");
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            };
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Some(r) = answer(sock).await {
                    handle(&app, &[format!("{SCHEME}://{}", r)]);
                }
            });
        }
    });
}

/// Answer one request; the link to open, if it was a valid one.
async fn answer(sock: tokio::net::TcpStream) -> Option<String> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let (rd, mut w) = sock.into_split();
    let mut rd = BufReader::new(rd).take(16 * 1024);
    let mut line = String::new();
    rd.read_line(&mut line).await.ok()?;
    // Skip the headers.
    loop {
        let mut h = String::new();
        if rd.read_line(&mut h).await.ok()? == 0 || h.trim().is_empty() {
            break;
        }
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let ok = method == "GET" && http_route(path).is_some();
    let (status, body) = if ok {
        ("200 OK", "<!doctype html><meta charset=utf-8><title>The Argonaut</title>\
             <p style=\"font:16px system-ui;margin:2em\">Opened in The Argonaut. You can close this tab.</p>")
    } else {
        ("404 Not Found", "This link does not open in The Argonaut.")
    };
    let _ = w
        .write_all(
            format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
                 Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await;
    ok.then(|| path.strip_prefix("/open/").map(str::to_string)).flatten()
}

/// Open the links in the app window (from a link click or a second launch).
pub fn handle(app: &tauri::AppHandle<Rt>, urls: &[String]) {
    let Some(r) = urls.iter().find_map(|u| route(u)) else {
        return;
    };
    log::info!("opening link: {r}");
    if let Some(p) = app.try_state::<Pending>() {
        *p.0.lock() = Some(r.clone());
    }
    let _ = app.emit("open-route", r);
    crate::tray::show_main(app);
}

/// Write `<dir>/<stem>.<ext>` pointing at `url`, as the platform's own link
/// file type, so a double-click opens it. Leaves an identical file alone.
pub fn write_link_file(dir: &Path, stem: &str, url: &str, title: &str) -> std::io::Result<()> {
    let stem = crate::paths::sanitize(stem);
    let (ext, body) = if cfg!(windows) {
        ("url", format!("[InternetShortcut]\r\nURL={url}\r\n"))
    } else if cfg!(target_os = "macos") {
        (
            "webloc",
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
                 \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>URL</key>\n\t\
                 <string>{}</string>\n</dict>\n</plist>\n",
                url.replace('&', "&amp;")
            ),
        )
    } else {
        let name = title.replace(['\n', '\r'], " ");
        (
            "desktop",
            format!("[Desktop Entry]\nType=Link\nName={name}\nURL={url}\nIcon=stashddl\n"),
        )
    };
    let path = dir.join(format!("{stem}.{ext}"));
    if std::fs::read_to_string(&path).is_ok_and(|old| old == body) {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    std::fs::write(path, body)
}

/// Write the link file as `<stem>` and remove one written earlier under
/// `old_stem` (e.g. the creator's id) that points at the same `url`.
pub fn write_link_file_renamed(
    dir: &Path,
    old_stem: &str,
    stem: &str,
    url: &str,
    title: &str,
) -> std::io::Result<()> {
    write_link_file(dir, stem, url, title)?;
    let (old, new) = (
        crate::paths::sanitize(old_stem),
        crate::paths::sanitize(stem),
    );
    if old != new {
        for ext in ["url", "webloc", "desktop"] {
            let p = dir.join(format!("{old}.{ext}"));
            // Only our own link to the same place (the URL is in every format).
            if std::fs::read_to_string(&p).is_ok_and(|b| {
                b.lines()
                    .any(|l| l.trim().ends_with(url) || l.contains(&format!(">{url}<")))
            }) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_links_stand_in_for_app_links() {
        let l = post_link(SiteId::Kemono, "patreon", "123", "a b");
        let h = http_link(&l).unwrap();
        assert_eq!(h, format!("http://127.0.0.1:{HTTP_PORT}/open/post/kemono/patreon/123/a%20b"));
        let path = h.split_once(&HTTP_PORT.to_string()).unwrap().1;
        assert_eq!(http_route(path), route(&l));
        assert_eq!(http_route("/open/post/kemono/patreon"), None);
        assert_eq!(http_route("/favicon.ico"), None);
    }

    #[tokio::test]
    async fn http_links_answer_and_open() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let get = |path: &'static str| async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut c = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            c.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut out = String::new();
            c.read_to_string(&mut out).await.unwrap();
            out
        };
        let client = tokio::spawn(get("/open/creator/kemono/patreon/9"));
        let (sock, _) = l.accept().await.unwrap();
        assert_eq!(answer(sock).await.as_deref(), Some("creator/kemono/patreon/9"));
        assert!(client.await.unwrap().starts_with("HTTP/1.1 200 OK"));
        let client = tokio::spawn(get("/elsewhere"));
        let (sock, _) = l.accept().await.unwrap();
        assert_eq!(answer(sock).await, None);
        assert!(client.await.unwrap().starts_with("HTTP/1.1 404"));
    }

    #[test]
    fn links_round_trip_to_routes() {
        let l = post_link(SiteId::Kemono, "patreon", "123", "456");
        assert_eq!(l, "stashddl://post/kemono/patreon/123/456");
        assert_eq!(route(&l).as_deref(), Some("/p/kemono/patreon/123/456"));
        let c = creator_link(SiteId::Cumst, "onlyfans", "some name");
        assert_eq!(route(&c).as_deref(), Some("/c/cumst/onlyfans/some%20name"));
        // Windows may pass the link with a trailing slash.
        assert_eq!(
            route("stashddl://creator/coomer/fansly/9/").as_deref(),
            Some("/c/coomer/fansly/9")
        );
        assert_eq!(route("stashddl://post/nosuchsite/a/b/c"), None);
        assert_eq!(route("stashddl://post/kemono/a/b"), None);
        assert_eq!(route("https://kemono.cr/patreon/user/1"), None);
        assert_eq!(
            route("argonaut://post/pawchive/patreon/some%20name/a%2Fb").as_deref(),
            Some("/p/pawchive/patreon/some%20name/a%2Fb")
        );
        let target = target("argonaut://creator/pawchive/patreon/123/").unwrap();
        assert_eq!(target.site, SiteId::Pawchive);
        assert_eq!(target.creator_id, "123");
        assert_eq!(target.post_id, None);
        assert_eq!(route("argonaut://post/pawchive/patreon/123"), None);
        assert_eq!(route("argonaut://post/pawchive/patreon/123/%00"), None);
    }

    #[test]
    fn link_file_is_written_once() {
        let dir = std::env::temp_dir().join(format!("stashddl-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_link_file(
            &dir,
            "456",
            "stashddl://post/kemono/patreon/123/456",
            "A post",
        )
        .unwrap();
        write_link_file(
            &dir,
            "456",
            "stashddl://post/kemono/patreon/123/456",
            "A post",
        )
        .unwrap();
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(files.len(), 1);
        let body = std::fs::read_to_string(files[0].path()).unwrap();
        assert!(body.contains("URL=stashddl://post/kemono/patreon/123/456"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn creator_link_is_renamed_from_its_id() {
        let dir = std::env::temp_dir().join(format!("stashddl-link-ren-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let url = "stashddl://creator/pawchive/patreon/9919437";
        write_link_file(&dir, "9919437", url, "9919437").unwrap();
        // Another link with an id-like name that isn't ours stays.
        write_link_file(
            &dir,
            "1234",
            "stashddl://creator/pawchive/patreon/1234",
            "x",
        )
        .unwrap();
        write_link_file_renamed(&dir, "9919437", "Afrobull", url, "Afrobull").unwrap();
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|n| n.starts_with("Afrobull.")),
            "{names:?}"
        );
        assert!(
            !names.iter().any(|n| n.starts_with("9919437.")),
            "{names:?}"
        );
        assert!(names.iter().any(|n| n.starts_with("1234.")), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

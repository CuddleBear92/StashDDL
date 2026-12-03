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

/// The app route (React Router path) for a `stashddl://` link.
pub fn route(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix(&format!("{SCHEME}:"))?
        .trim_start_matches('/');
    let rest = rest.split(['?', '#']).next()?.trim_end_matches('/');
    let parts: Vec<String> = rest
        .split('/')
        .map(|p| {
            urlencoding::decode(p)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| p.to_string())
        })
        .collect();
    let valid = |p: &[String]| p.iter().all(|x| !x.is_empty()) && SiteId::parse(&p[0]).is_ok();
    // Route segments are encoded again for the router.
    match parts.first().map(String::as_str) {
        Some("post") if parts.len() == 5 && valid(&parts[1..]) => Some(format!(
            "/p/{}/{}/{}/{}",
            parts[1],
            enc(&parts[2]),
            enc(&parts[3]),
            enc(&parts[4])
        )),
        Some("creator") if parts.len() == 4 && valid(&parts[1..]) => Some(format!(
            "/c/{}/{}/{}",
            parts[1],
            enc(&parts[2]),
            enc(&parts[3])
        )),
        _ => None,
    }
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
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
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

#[cfg(test)]
mod tests {
    use super::*;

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
}

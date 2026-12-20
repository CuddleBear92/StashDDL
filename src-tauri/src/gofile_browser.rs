//! Gofile without a Premium token: the user opens the link's own page in a
//! window and downloads there, as on gofile.io. The app only catches the
//! files that window downloads and takes them in as the post's files, so
//! naming, folders, hashes, Hydrus and the library work as for any download.
//! Nothing here calls Gofile's API or acts on the page for the user.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use rusqlite::{params, OptionalExtension};
use tauri::webview::DownloadEvent;
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::core::{Core, Rt};
use crate::error::{Error, Result};
use crate::external::{ExtFile, Host};
use crate::sites::SiteId;

const GOFILE_PAGE: &str = "https://gofile.io/d/";

/// The post a Gofile window was opened from.
#[derive(Clone, Debug)]
struct PostKey {
    site: SiteId,
    service: String,
    creator_id: String,
    post_id: String,
}

/// A download the window started: the post, the link, and the file.
#[derive(Clone, Debug)]
struct Pending {
    post: PostKey,
    code: String,
    file_id: Option<String>,
    name: String,
}

/// Downloads under way, by the staging path the window writes to.
static PENDING: LazyLock<Mutex<HashMap<PathBuf, Pending>>> = LazyLock::new(Default::default);

/// The content code of a Gofile share link (`gofile.io/d/{code}`).
fn share_code(link: &str) -> Option<String> {
    let url = url::Url::parse(link).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    if url.scheme() != "https" || !(host == "gofile.io" || host == "www.gofile.io") {
        return None;
    }
    let code = url.path().strip_prefix("/d/")?.trim_end_matches('/');
    (!code.is_empty() && code.len() <= 64 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then(|| code.to_string())
}

/// The file id and name of a download from Gofile's file servers
/// (`https://storeN.gofile.io/download/{...}/{file id}/{name}`).
fn file_of_download(url: &str) -> Option<(Option<String>, Option<String>)> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    if url.scheme() != "https" || !host.ends_with(".gofile.io") {
        return None;
    }
    let parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if parts.first() != Some(&"download") || parts.len() < 3 {
        return Some((None, None));
    }
    let name = parts.last().map(|n| {
        percent_encoding::percent_decode_str(n).decode_utf8_lossy().into_owned()
    });
    let id = parts[parts.len() - 2];
    let id = (id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then(|| id.to_string());
    Some((id, name))
}

/// A file name safe to stage on any system (the final name comes from the
/// folder pattern, as for other downloads).
fn safe_name(name: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect();
    let n = n.trim().trim_matches('.').to_string();
    if n.is_empty() { "gofile-file".into() } else { n.chars().take(200).collect() }
}

/// The URL a caught file is known by in the post: the link plus the file,
/// as Gofile listings name files, so a later Premium listing matches it.
fn file_url(code: &str, file_id: Option<&str>, name: &str) -> String {
    match file_id {
        Some(id) => format!("{GOFILE_PAGE}{code}#{id}"),
        None => {
            use sha2::{Digest, Sha256};
            let h = hex::encode(Sha256::digest(name.as_bytes()));
            format!("{GOFILE_PAGE}{code}#n{}", &h[..16])
        }
    }
}

fn staging_dir(core: &Core) -> PathBuf {
    core.dirs.data.join("gofile-browser")
}

/// The window's title: what to do, and how many files were saved so far.
fn window_title(saved: usize) -> String {
    match saved {
        0 => "Gofile — click Download on each file; The Argonaut saves them to the post".into(),
        1 => "Gofile — 1 file saved to the post; click Download on the next".into(),
        n => format!("Gofile — {n} files saved to the post; click Download on the next"),
    }
}

/// A fresh path in the staging folder for a caught file.
fn new_staging_path(core: &Core, name: &str) -> Option<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let dir = staging_dir(core).join(format!("{}-{nanos:x}", crate::db::now()));
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(name))
}

/// Files caught for a link, as the post's files (with any listing's).
pub(crate) fn files_for(conn: &rusqlite::Connection, link: &str) -> Vec<ExtFile> {
    let Some(code) = share_code(link) else { return Vec::new() };
    let Ok(mut st) = conn.prepare_cached(
        "SELECT file FROM gofile_browser_files WHERE code = ?1 ORDER BY added_at",
    ) else {
        return Vec::new();
    };
    st.query_map([code], |r| r.get::<_, String>(0))
        .map(|rows| {
            rows.flatten()
                .filter_map(|f| serde_json::from_str(&f).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// The file the Gofile window saved for this job's file, if it's waiting.
pub(crate) fn staged_for(core: &Core, url: &str) -> Option<PathBuf> {
    let conn = core.db.conn().ok()?;
    let staged: String = conn
        .query_row(
            "SELECT staged FROM gofile_browser_files WHERE url = ?1 AND staged IS NOT NULL",
            [url],
            |r| r.get(0),
        )
        .optional()
        .ok()??;
    let path = PathBuf::from(staged);
    // Only files in the app's own staging folder are taken in.
    (path.starts_with(staging_dir(core)) && path.is_file()).then_some(path)
}

/// The job took the staged file in (it's moved away now).
pub(crate) fn taken(core: &Core, url: &str) {
    if let Ok(conn) = core.db.conn() {
        let _ = conn.execute(
            "UPDATE gofile_browser_files SET staged = NULL WHERE url = ?1",
            [url],
        );
    }
}

/// Moves a staged file to the job's partial file (copying across drives).
pub(crate) async fn move_staged(from: &Path, to: &Path) -> Result<()> {
    move_file(from, to).await?;
    if let Some(dir) = from.parent() {
        let _ = tokio::fs::remove_dir(dir).await;
    }
    Ok(())
}

/// Moves a file (copying across drives).
async fn move_file(from: &Path, to: &Path) -> Result<()> {
    if let Some(dir) = to.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    if tokio::fs::rename(from, to).await.is_err() {
        tokio::fs::copy(from, to).await?;
        let _ = tokio::fs::remove_file(from).await;
    }
    Ok(())
}

/// A Gofile link of a post and how many of its files were saved from its
/// window so far.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostLink {
    pub url: String,
    pub caught: usize,
}

/// The post's Gofile links (the ones its downloads look up), with progress.
pub fn post_links(
    core: &Core,
    site: SiteId,
    service: &str,
    creator_id: &str,
    post_id: &str,
) -> Result<Vec<PostLink>> {
    let conn = core.db.conn()?;
    let Some(post) = Core::cached_post_on(&conn, site, service, creator_id, post_id)? else {
        return Ok(Vec::new());
    };
    let post = core.with_cached_extras(&conn, post);
    let mut out: Vec<PostLink> = Vec::new();
    for link in Core::required_external_links(&post, &core.settings()) {
        let Some(code) = share_code(&link) else { continue };
        let url = format!("{GOFILE_PAGE}{code}");
        if out.iter().any(|l| l.url == url) {
            continue;
        }
        let caught = files_for(&conn, &url).len();
        out.push(PostLink { url, caught });
    }
    Ok(out)
}

/// Opens a Gofile link of a post in its own window. Files downloaded there
/// are saved as that post's files.
pub fn open(
    app: &tauri::AppHandle<Rt>,
    site: SiteId,
    service: String,
    creator_id: String,
    post_id: String,
    link: &str,
) -> Result<()> {
    let code = share_code(link).ok_or_else(|| Error::other("not a Gofile link"))?;
    let core = app.state::<Arc<Core>>().inner().clone();
    if core.http.network.is_paused() {
        return Err(Error::other("Network is paused"));
    }
    let label = format!("gofile-{}", code.to_ascii_lowercase());
    if let Some(w) = app.get_webview_window(&label) {
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    let post = PostKey { site, service, creator_id, post_id };
    let url: tauri::Url = format!("{GOFILE_PAGE}{code}")
        .parse()
        .map_err(|_| Error::other("bad Gofile link"))?;
    let network = core.http.network.clone();
    let (core2, app2, code2, label2) = (core.clone(), app.clone(), code.clone(), label.clone());
    WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url))
        .title(&window_title(files_for(&*core.db.conn()?, link).len()))
        .inner_size(1100.0, 780.0)
        // Gofile's own pages, its file servers and what its page loads; the
        // network pause stops it like everything else.
        .on_navigation(move |_| !network.is_paused())
        // Gofile's Download button can open the file in a new tab. A file
        // from its servers is loaded in this window instead, so the download
        // below catches it; other pop-ups are refused.
        .on_new_window({
            let (app, label) = (app.clone(), label.clone());
            move |url, _| {
                if file_of_download(url.as_str()).is_some() {
                    let (app, label) = (app.clone(), label.clone());
                    tauri::async_runtime::spawn(async move {
                        if let Some(w) = app.get_webview_window(&label) {
                            let _ = w.navigate(url);
                        }
                    });
                } else {
                    log::info!("Gofile window: a pop-up to {} was refused", url.host_str().unwrap_or("?"));
                }
                tauri::webview::NewWindowResponse::Deny
            }
        })
        .on_download(move |_, event| match event {
            // Where the system asks first (Windows), the file is written
            // straight to the staging folder.
            DownloadEvent::Requested { url, destination } => {
                let Some((file_id, name)) = file_of_download(url.as_str()) else {
                    log::info!("Gofile window: a download from outside Gofile was refused");
                    return false;
                };
                let name = safe_name(
                    name.as_deref()
                        .or_else(|| destination.file_name().and_then(|n| n.to_str()))
                        .unwrap_or("gofile-file"),
                );
                let Some(target) = new_staging_path(&core2, &name) else { return false };
                *destination = target.clone();
                PENDING.lock().insert(target, Pending {
                    post: post.clone(),
                    code: code2.clone(),
                    file_id,
                    name,
                });
                let _ = app2.emit("gofile-window", serde_json::json!({ "phase": "downloading" }));
                true
            }
            DownloadEvent::Finished { url, path, success } => {
                let Some(path) = path else { return true };
                let pending = PENDING.lock().remove(&path);
                let (p, moved_in) = match pending {
                    Some(p) => (p, false),
                    // Linux's WebKit doesn't ask first: the file lands in the
                    // Downloads folder, and a file from Gofile's servers is
                    // moved from there into the staging folder.
                    None => match file_of_download(url.as_str()) {
                        Some((file_id, name)) if success => {
                            let name = safe_name(
                                name.as_deref()
                                    .or_else(|| path.file_name().and_then(|n| n.to_str()))
                                    .unwrap_or("gofile-file"),
                            );
                            (Pending { post: post.clone(), code: code2.clone(), file_id, name }, true)
                        }
                        _ => return true,
                    },
                };
                if !success {
                    let _ = std::fs::remove_file(&path);
                    let _ = path.parent().map(std::fs::remove_dir);
                    let _ = app2.emit("gofile-window", serde_json::json!({ "phase": "failed" }));
                    return true;
                }
                let (core, app, label) = (core2.clone(), app2.clone(), label2.clone());
                tauri::async_runtime::spawn(async move {
                    let staged = if moved_in {
                        match new_staging_path(&core, &p.name) {
                            Some(to) => move_file(&path, &to).await.map(|_| to),
                            None => Err(Error::other("could not make the staging folder")),
                        }
                    } else {
                        Ok(path)
                    };
                    match staged.and_then(|path| take_in(&core, &p, &path)) {
                        Ok(n) => {
                            log::info!("Gofile window: {} saved to its post ({n} queued)", p.name);
                            let saved = core
                                .db
                                .conn()
                                .map(|c| files_for(&c, &format!("{GOFILE_PAGE}{}", p.code)).len())
                                .unwrap_or(0);
                            if let Some(w) = app.get_webview_window(&label) {
                                let _ = w.set_title(&window_title(saved));
                            }
                            let _ = app.emit("gofile-window", serde_json::json!({ "phase": "saved", "name": p.name, "link": format!("{GOFILE_PAGE}{}", p.code), "saved": saved }));
                        }
                        Err(e) => {
                            log::warn!("Gofile window: could not take in {}: {e}", p.name);
                            let _ = app.emit("gofile-window", serde_json::json!({ "phase": "failed" }));
                        }
                    }
                });
                true
            }
            _ => true,
        })
        .build()
        .map_err(|e| Error::other(format!("could not open the Gofile window: {e}")))?;
    Ok(())
}

/// Records a caught file as the post's file and queues it; the queue moves
/// it into place under the post's folder and name.
fn take_in(core: &Arc<Core>, p: &Pending, staged: &Path) -> Result<usize> {
    let size = std::fs::metadata(staged)?.len() as i64;
    let url = file_url(&p.code, p.file_id.as_deref(), &p.name);
    let file = ExtFile {
        url: url.clone(),
        name: p.name.clone(),
        size: Some(size),
        host: Host::Gofile,
        sha256: None,
        md5: None,
        uploaded: None,
    };
    let conn = core.db.conn()?;
    // A file downloaded again replaces the earlier staged copy.
    if let Some(old) = conn
        .query_row(
            "SELECT staged FROM gofile_browser_files WHERE url = ?1 AND staged IS NOT NULL",
            [&url],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        let old = PathBuf::from(old);
        if old != staged && old.starts_with(staging_dir(core)) {
            let _ = std::fs::remove_file(&old);
            let _ = old.parent().map(std::fs::remove_dir);
        }
    }
    conn.execute(
        "INSERT INTO gofile_browser_files (url, code, file, staged, added_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(url) DO UPDATE SET file = excluded.file, staged = excluded.staged,
           added_at = excluded.added_at",
        params![url, p.code, serde_json::to_string(&file)?, staged.to_string_lossy(), crate::db::now()],
    )?;
    let k = &p.post;
    let Some(post) = Core::cached_post_on(&conn, k.site, &k.service, &k.creator_id, &k.post_id)? else {
        return Err(Error::other("the post isn't stored any more"));
    };
    let post = core.with_cached_extras(&conn, post);
    let creator_name: String = conn
        .query_row(
            "SELECT name FROM creators WHERE site = ?1 AND service = ?2 AND id = ?3",
            params![k.site.as_str(), k.service, k.creator_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
        .unwrap_or_else(|| k.creator_id.clone());
    drop(conn);
    core.enqueue_post_files(&post, &creator_name, 10, Some(&[url]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_gofile_share_links_open() {
        assert_eq!(share_code("https://gofile.io/d/shWAAwtV").as_deref(), Some("shWAAwtV"));
        assert_eq!(share_code("https://www.gofile.io/d/ab-12/").as_deref(), Some("ab-12"));
        assert_eq!(share_code("http://gofile.io/d/abc"), None);
        assert_eq!(share_code("https://evil.example/d/abc"), None);
        assert_eq!(share_code("https://gofile.io/d/"), None);
        assert_eq!(share_code("https://gofile.io/d/a%2Fb"), None);
    }

    #[test]
    fn downloads_are_only_taken_from_gofile_servers() {
        let (id, name) = file_of_download(
            "https://store7.gofile.io/download/web/0b1c2d3e-4f5a/My%20Video%20(1).mp4",
        )
        .unwrap();
        assert_eq!(id.as_deref(), Some("0b1c2d3e-4f5a"));
        assert_eq!(name.as_deref(), Some("My Video (1).mp4"));
        assert!(file_of_download("https://example.com/download/web/x/y.zip").is_none());
        assert!(file_of_download("http://store1.gofile.io/download/web/x/y.zip").is_none());
        // A Gofile host with an unexpected path: taken, named from the browser.
        assert_eq!(file_of_download("https://store1.gofile.io/other"), Some((None, None)));
    }

    #[test]
    fn staged_names_are_safe_and_urls_match_listings() {
        assert_eq!(safe_name("../a:b*c?.zip"), "_a_b_c_.zip");
        assert_eq!(safe_name("..."), "gofile-file");
        assert_eq!(file_url("abc", Some("f1"), "x.zip"), "https://gofile.io/d/abc#f1");
        let by_name = file_url("abc", None, "x.zip");
        assert!(by_name.starts_with("https://gofile.io/d/abc#n") && by_name.len() == "https://gofile.io/d/abc#n".len() + 16);
    }
}

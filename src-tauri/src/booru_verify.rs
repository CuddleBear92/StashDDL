//! Recover files whose booru advertised a different MD5 than it served.
//! Only an exact match is kept, as a new hash-addressed file.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use r2d2_sqlite::rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use tauri::Emitter;
use tokio::io::AsyncWriteExt;

use crate::boorus::{self, Booru, TagBlacklist};
use crate::core::Core;
use crate::db::now;
use crate::error::{Error, Result};

const SOURCE_IDLE: Duration = Duration::from_secs(60);
const MAX_BYTES: u64 = 512 * 1024 * 1024;
const RETRY_SECS: i64 = 60 * 60;
const MISMATCH_SECS: i64 = 7 * 86_400;
static NEXT_PART: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
struct Candidate {
    md5: String,
    post: String,
}

fn candidate(conn: &Connection, booru: &str, at: i64) -> Result<Option<Candidate>> {
    Ok(conn.query_row(
        "WITH wanted AS MATERIALIZED (
           SELECT DISTINCT bad.md5 FROM booru_posts bad
           WHERE bad.md5_ok = 0 AND bad.sha256 IS NOT NULL AND bad.md5 IS NOT NULL
             AND length(bad.md5) = 32 AND bad.md5 NOT GLOB '*[^0-9a-f]*'
             AND EXISTS (SELECT 1 FROM library_files l WHERE l.sha256 = bad.sha256
                         AND l.missing_at IS NULL AND l.extracted_to IS NULL)
             AND NOT EXISTS (SELECT 1 FROM booru_hash_checks v WHERE v.md5 = bad.md5 AND v.matched = 1)
             AND NOT EXISTS (SELECT 1 FROM library_files l
                             WHERE l.md5 = bad.md5 AND l.sha256 IS NOT NULL AND l.missing_at IS NULL)
             AND NOT EXISTS (SELECT 1 FROM blocked_files b WHERE b.md5 = bad.md5)
         )
         SELECT c.md5, c.post_id FROM wanted w CROSS JOIN booru_posts c ON c.md5 = w.md5 AND c.booru = ?1
         LEFT JOIN booru_hash_checks a ON a.md5 = c.md5 AND a.booru = c.booru AND a.post_id = c.post_id
         WHERE c.hidden IS NULL AND COALESCE(a.next_at, 0) <= ?2
           AND NOT EXISTS (SELECT 1 FROM booru_blocked b
                           WHERE (b.booru = c.booru AND b.post_id = c.post_id) OR b.md5 = c.md5)
         ORDER BY c.md5_ok IS 0, COALESCE(a.next_at, 0), c.md5, c.post_id LIMIT 1",
        params![booru, at], |r| Ok(Candidate { md5: r.get(0)?, post: r.get(1)? }),
    ).optional()?)
}

fn idle(core: &Core, b: Booru) -> bool {
    let s = core.settings();
    let source = b.source_key();
    s.boorus.verify_mismatches
        && s.boorus.account(b).enabled
        && !s.paused
        && !crate::tray::in_use(&core.app)
        && !core.holds.disk_full()
        && !s.disabled_sources.contains(&source)
        && !core.holds.held().iter().any(|key| key == &source)
        && !core.site_slots.lock().get(&source).is_some_and(|(active, _)| *active > 0)
        && boorus::idle_for(b, SOURCE_IDLE)
}

fn allowed_url(b: Booru, url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty() && url.password().is_none()
        && url.port().is_none()
        && Booru::for_url(url.as_str()) == Some(b)
}

// Guard only the files this task created. A cancelled or failed transfer
// never leaves a candidate in the library or changes an existing file.
struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) { if !self.0.as_os_str().is_empty() { let _ = std::fs::remove_file(&self.0); } }
}

struct Verified {
    part: Temporary,
    root: PathBuf,
    ext: String,
    sha: String,
    bytes: u64,
}

async fn verify(core: &Core, b: Booru, c: &Candidate) -> Result<Option<Verified>> {
    if c.post.is_empty() || !c.post.bytes().all(|x| x.is_ascii_alphanumeric() || matches!(x, b'-' | b'_')) {
        return Ok(None);
    }
    let settings = core.settings();
    let acct = settings.boorus.account(b);
    let Some(post) = boorus::verification_post(&core.http, b, &acct, &c.post).await? else { return Ok(None) };
    // A post changing to advertise a different file isn't a hash match.
    if post.hidden.is_some() || post.md5.as_deref().is_some_and(|h| !h.eq_ignore_ascii_case(&c.md5)) {
        return Ok(None);
    }
    {
        let conn = core.db.conn()?;
        if TagBlacklist::new(settings.boorus.blocked_tags.iter()).with_boorus(&settings.boorus)
            .hit_file(&conn, &post).is_some() {
            return Ok(None);
        }
    }
    let Some(url) = post.file_url.as_deref().and_then(|u| reqwest::Url::parse(u).ok()).filter(|u| allowed_url(b, u)) else { return Ok(None) };
    let client = core.http.builder()?
        .no_gzip().no_brotli()
        .connect_timeout(Duration::from_secs(20)).timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() < 4 && allowed_url(b, attempt.url()) { attempt.follow() }
            else { attempt.stop() }
        })).build()?;
    let req = Booru::file_request(client.get(url.clone()), url.as_str());
    let mut network = core.http.network.enter()?;
    let mut response = network.run(req.send()).await??;
    if matches!(response.status().as_u16(), 429 | 503) {
        let retry = response.headers().get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<u64>().ok()).unwrap_or(600);
        boorus::rest(b, Duration::from_secs(retry.clamp(600, 86_400)), "idle verification: server asked us to wait");
        return Err(Error::other("Verification source asked us to wait"));
    }
    if response.status() != reqwest::StatusCode::OK
        || response.content_length().is_some_and(|bytes| bytes > MAX_BYTES) {
        return Err(Error::other("Verification file unavailable or over the 512 MiB limit"));
    }
    let ext = response.url().path().rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| (1..=5).contains(&e.len()) && e.bytes().all(|x| x.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "bin".into());
    let root = crate::storage::absolute_root(&core.dirs, &settings.download_root);
    let booru_root = boorus::booru_root(&root.to_string_lossy());
    tokio::fs::create_dir_all(&booru_root).await?;
    let path = booru_root.join(format!(".verify-{}-{}-{}.part", now(), std::process::id(), NEXT_PART.fetch_add(1, Ordering::Relaxed)));
    let (part, mut file) = {
        let file = tokio::fs::OpenOptions::new().create_new(true).write(true).open(&path).await?;
        (Temporary(path), file)
    };
    let (mut md5, mut sha256, mut bytes) = (md5::Md5::new(), Sha256::new(), 0u64);
    while let Some(chunk) = network.run(response.chunk()).await?? {
        bytes += chunk.len() as u64;
        crate::activity::received(chunk.len());
        if bytes > MAX_BYTES { return Err(Error::other("Verification file exceeded 512 MiB")); }
        md5.update(&chunk);
        sha256.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.sync_all().await?;
    drop(file);
    if bytes == 0 || hex::encode(md5.finalize()) != c.md5 { return Ok(None); }
    Ok(Some(Verified { part, root, ext, sha: hex::encode(sha256.finalize()), bytes }))
}

fn record(conn: &Connection, b: Booru, c: &Candidate, wait: i64, hash: Option<&str>) -> Result<()> {
    conn.execute(
        "INSERT INTO booru_hash_checks (md5, booru, post_id, next_at, matched, sha256)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(md5, booru, post_id) DO UPDATE SET
           next_at = excluded.next_at, matched = excluded.matched, sha256 = excluded.sha256",
        params![c.md5, b.key(), c.post, now() + wait, hash.is_some(), hash],
    )?;
    Ok(())
}

fn record_deferred(core: &Core, b: Booru, c: &Candidate, delay: i64) -> Result<()> {
    let conn = core.db.conn()?;
    record(&conn, b, c, delay, None)
}

/// The existing variant is never modified. The on-disk create and library
/// insertion both avoid replacing an existing copy or a provenance row.
fn keep(core: &Core, b: Booru, c: &Candidate, v: Verified) -> Result<()> {
    let post_id = format!("booru-{}-{}", b.key(), c.post);
    let creator_id = format!("hash-verified-{}", b.key());
    if core.md5_blocked(&c.md5) || core.hash_blocked_for(&v.sha, ("kemono", "booru", creator_id.as_str())) {
        return Err(Error::other("The verified file is blacklisted"));
    }
    let path = boorus::booru_file_path(&v.root.to_string_lossy(), &v.sha, &v.ext);
    let conn = core.db.conn()?;
    let known = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM library_files WHERE sha256 = ?1 AND missing_at IS NULL)",
        [&v.sha], |r| r.get::<_, bool>(0),
    )?;
    if !known {
        std::fs::create_dir_all(path.parent().ok_or_else(|| Error::other("No verification destination"))?)?;
        // Hard link atomically publishes the fully checked file without overwrite.
        // If the volume doesn't support links, copy to a file we exclusively created.
        let created = install(&v.part.0, &path)?;
        if !created { return Err(Error::other("Verification destination already exists without a library entry")); }
        let mut saved = Temporary(path.clone());
        conn.execute(
            "INSERT INTO library_files (site, service, creator_id, post_id, url, dest, name, sha256, md5, size, completed_at)
             VALUES ('kemono', 'booru', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![creator_id, post_id, b.post_url(&c.post), path.to_string_lossy(), format!("{}.{}", c.post, v.ext),
                    v.sha, c.md5, v.bytes as i64, now()],
        )?;
        saved.0.clear();
    }
    record(&conn, b, c, MISMATCH_SECS, Some(&v.sha))?;
    let _ = core.app.emit("downloads-changed", ());
    Ok(())
}

fn install(from: &Path, to: &Path) -> Result<bool> {
    if std::fs::hard_link(from, to).is_ok() { return Ok(true); }
    let mut target = match std::fs::OpenOptions::new().write(true).create_new(true).open(to) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let outcome = (|| -> std::io::Result<()> {
        std::io::copy(&mut std::fs::File::open(from)?, &mut target)?;
        target.sync_all()
    })();
    drop(target);
    if let Err(e) = outcome {
        let _ = std::fs::remove_file(to);
        return Err(e.into());
    }
    Ok(true)
}

/// At most one candidate per call. Leave the candidate due if ordinary
/// activity resumes during the transfer. Errors are recorded with cooldowns.
pub(crate) async fn step(core: &Arc<Core>, boorus: Vec<Booru>) -> Result<bool> {
    for b in boorus {
        if !idle(core, b) || boorus::is_resting(b) { continue; }
        let c = { let conn = core.db.conn()?; candidate(&conn, b.key(), now())? };
        let Some(c) = c else { continue };
        let work = crate::activity::start("booru-verify", "Checking an original booru file");
        work.detail(b.host());
        let result = tokio::select! {
            biased;
            _ = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if !idle(core, b) { break; }
                }
            } => return Ok(false),
            result = verify(core, b, &c) => result,
        };
        if !idle(core, b) { return Ok(false); }
        match result {
            Ok(Some(v)) => {
                let owner = core.clone();
                let candidate = c.clone();
                let result = tokio::task::spawn_blocking(move || keep(&owner, b, &candidate, v))
                    .await.map_err(|e| Error::other(e.to_string()))?;
                if let Err(e) = result {
                    log::warn!("{} #{}: could not keep the verified copy: {e}", b.key(), c.post);
                    record_deferred(core, b, &c, RETRY_SECS)?;
                } else {
                    log::info!("{} #{}: found a file matching the advertised MD5", b.key(), c.post);
                }
            }
            Ok(None) => record_deferred(core, b, &c, MISMATCH_SECS)?,
            Err(e) => {
                log::info!("{} #{}: verification paused: {e}", b.key(), c.post);
                record_deferred(core, b, &c, RETRY_SECS)?;
            }
        }
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_known_mismatches_and_skips_missing_blocked_and_tried_copies() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("
            CREATE TABLE library_files (md5 TEXT, sha256 TEXT, missing_at INTEGER, extracted_to TEXT);
            CREATE TABLE booru_posts (booru TEXT, post_id TEXT, md5 TEXT, sha256 TEXT, md5_ok INTEGER, hidden TEXT);
            CREATE TABLE booru_blocked (md5 TEXT, booru TEXT, post_id TEXT);
            CREATE TABLE blocked_files (md5 TEXT);
            CREATE TABLE booru_hash_checks
                (md5 TEXT, booru TEXT, post_id TEXT, next_at INTEGER, matched INT, sha256 TEXT,
                 PRIMARY KEY(md5,booru,post_id));
            INSERT INTO library_files VALUES ('bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 'stored-sha', NULL, NULL);
            INSERT INTO booru_posts VALUES
                ('xbooru','11','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','stored-sha',0,NULL),
                ('gelbooru','22','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',NULL,NULL,NULL),
                ('gelbooru','33','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',NULL,NULL,'deleted');
        ").unwrap();
        let pick = |b| candidate(&db, b, 100).unwrap();
        assert_eq!(pick("gelbooru").unwrap().post, "22");
        db.execute("INSERT INTO booru_blocked VALUES (NULL,'gelbooru','22')", []).unwrap();
        assert!(pick("gelbooru").is_none());
        db.execute("DELETE FROM booru_blocked", []).unwrap();
        let b = Booru::parse("gelbooru").unwrap();
        record(&db, b, &pick("gelbooru").unwrap(), MISMATCH_SECS, None).unwrap();
        assert!(pick("gelbooru").is_none());
        let origin = Booru::parse("xbooru").unwrap();
        record(&db, origin, &pick("xbooru").unwrap(), 0, Some("verified-sha")).unwrap();
        assert!(pick("xbooru").is_none());
        db.execute("DELETE FROM booru_hash_checks", []).unwrap();
        db.execute("UPDATE library_files SET missing_at = 1234", []).unwrap();
        assert!(pick("xbooru").is_none());
    }

    #[test]
    fn never_overwrites_existing_destination() {
        let dir = std::env::temp_dir().join(format!("stashddl-verify-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("candidate.part");
        let existing = dir.join("existing.mp4");
        let new = dir.join("new.mp4");
        std::fs::write(&part, b"new and verified").unwrap();
        std::fs::write(&existing, b"keep this").unwrap();
        let _ = std::fs::remove_file(&new);
        assert!(!install(&part, &existing).unwrap());
        assert_eq!(std::fs::read(&existing).unwrap(), b"keep this");
        assert!(install(&part, &new).unwrap());
        assert_eq!(std::fs::read(&new).unwrap(), b"new and verified");
        for p in [&part, &existing, &new] { let _ = std::fs::remove_file(p); }
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn only_uses_recognized_https_sources() {
        let b = Booru::parse("xbooru").unwrap();
        let url = |s| reqwest::Url::parse(s).unwrap();
        assert!(allowed_url(b, &url("https://img.xbooru.com/media/sample.mp4")));
        assert!(!allowed_url(b, &url("https://xbooru.com@127.0.0.1/media")));
        assert!(!allowed_url(b, &url("http://img.xbooru.com/media")));
        assert!(!allowed_url(b, &url("https://img.xbooru.com:8080/media")));
    }
}

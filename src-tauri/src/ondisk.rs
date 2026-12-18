//! Files of a post that are already in the download folder but not in the
//! library (downloaded by an earlier version, under another folder or file
//! name pattern, or from another site's copy of the post): found by name in
//! the post's folders so queueing records them instead of fetching them
//! again.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use r2d2_sqlite::rusqlite::params;

use crate::paths::{self, PostPaths};
use crate::settings::Settings;
use crate::sites::{MediaFile, Post, SiteId};

/// Folder listings, kept a little while: a bulk queue looks in the same
/// creator folder for every post.
type Listing = Arc<Vec<(String, PathBuf)>>;
static DIRS: OnceLock<Mutex<HashMap<PathBuf, (Instant, Listing)>>> = OnceLock::new();
const KEEP: Duration = Duration::from_secs(60);

/// The sub-folders of `dir` (name, path), from the cache when fresh.
fn subdirs(dir: &Path) -> Listing {
    let cache = DIRS.get_or_init(Default::default);
    if let Some((at, l)) = cache.lock().get(dir) {
        if at.elapsed() < KEEP {
            return l.clone();
        }
    }
    let list: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .collect()
        })
        .unwrap_or_default();
    let list = Arc::new(list);
    let mut c = cache.lock();
    if c.len() > 256 {
        c.retain(|_, (at, _)| at.elapsed() < KEEP);
    }
    c.insert(dir.to_path_buf(), (Instant::now(), list.clone()));
    list
}

/// Folders the post's files may be in: its folder under the current
/// pattern, and folders named with its post ID in the creator's folders
/// (the current one, and those its earlier downloads went to).
fn post_dirs(conn: &crate::db::Conn, post: &Post, pp: &PostPaths) -> Vec<PathBuf> {
    let mut dirs = vec![pp.post_dir.clone()];
    if pp.post_dir == pp.creator_dir {
        return dirs; // no post folders: files sit in the creator folder
    }
    let mut creators: Vec<PathBuf> = vec![pp.creator_dir.clone()];
    for site in SiteId::ALL {
        let Ok(mut st) = conn.prepare_cached(
            "SELECT dest FROM downloads WHERE site = ?1 AND service = ?2 AND creator_id = ?3 LIMIT 20",
        ) else {
            continue;
        };
        let dests: Vec<String> = st
            .query_map(params![site.as_str(), post.service, post.creator_id], |r| r.get(0))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default();
        for d in dests {
            if let Some(c) = Path::new(&d).parent().and_then(Path::parent) {
                if !creators.iter().any(|x| x == c) {
                    creators.push(c.to_path_buf());
                }
            }
        }
    }
    let tag = format!("[{}]", paths::sanitize(&post.id));
    for c in creators {
        for (name, path) in subdirs(&c).iter() {
            if name.contains(&tag) && !dirs.contains(path) {
                dirs.push(path.clone());
            }
        }
    }
    dirs
}

/// Files in `dirs` (not their sub-folders): name, path, size. Unfinished
/// downloads, empty files and StashDDL's own post files are left out.
fn files_in(dirs: &[PathBuf]) -> Vec<(String, PathBuf, i64)> {
    let mut out = Vec::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(d) else { continue };
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() || m.len() == 0 {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let low = name.to_ascii_lowercase();
            if low.ends_with(".part") || low == "post.json" || low.ends_with(".url") || low.ends_with(".desktop") || low.ends_with(".webloc") {
                continue;
            }
            out.push((name, e.path(), m.len() as i64));
        }
    }
    out
}

/// The files of `wanted` (index in the post, file) already on disk, by URL.
/// A file matches by the name the current pattern gives it, by its own name
/// (after an index or other prefix, when no other file of the post has that
/// name), or by its SHA-256 as the name; never two files to one on disk, and
/// never with a different size than the site gives.
pub fn find(
    conn: &crate::db::Conn,
    s: &Settings,
    post: &Post,
    pp: &PostPaths,
    wanted: &[(usize, &MediaFile)],
    taken: &HashSet<String>,
) -> HashMap<String, (PathBuf, i64)> {
    let mut found = HashMap::new();
    if wanted.is_empty() {
        return found;
    }
    let dirs = post_dirs(conn, post, pp);
    let mut disk = files_in(&dirs);
    // Library files are some file's already (this post's, or another
    // site's copy of it).
    let in_library = |p: &str| {
        conn.prepare_cached("SELECT 1 FROM library_files WHERE dest = ?1 LIMIT 1")
            .and_then(|mut st| st.exists([p]))
            .unwrap_or(true)
    };
    disk.retain(|(_, p, _)| {
        let p = p.to_string_lossy();
        !taken.contains(&*p) && !in_library(&p)
    });
    if disk.is_empty() {
        return found;
    }
    let count = post.files.len();
    let mut used: HashSet<PathBuf> = HashSet::new();
    let size_ok = |f: &MediaFile, len: i64| f.size.is_none_or(|sz| sz <= 0 || sz == len);
    // Names that more than one of the post's files have.
    let mut seen: HashMap<String, usize> = HashMap::new();
    for f in &post.files {
        *seen.entry(paths::sanitize(&f.name).to_lowercase()).or_default() += 1;
    }
    let mut take = |found: &mut HashMap<String, (PathBuf, i64)>,
                    f: &MediaFile,
                    pick: &dyn Fn(&str) -> bool| {
        if found.contains_key(&f.url) {
            return;
        }
        if let Some((_, p, len)) = disk
            .iter()
            .find(|(n, p, len)| {
                !used.contains(p) && size_ok(f, *len) && pick(n)
                    && crate::download::verify_existing(p, f.sha256.as_deref(), f.md5.as_deref())
            })
        {
            used.insert(p.clone());
            found.insert(f.url.clone(), (p.clone(), *len));
        }
    };
    // The name the current pattern gives it first, for every file.
    for (idx, f) in wanted {
        let expected = paths::file_name(s, post, f, *idx, count);
        take(&mut found, f, &|n| n == expected);
    }
    for (_, f) in wanted {
        if let Some(h) = f.sha256.as_deref().filter(|h| h.len() == 64) {
            let h = h.to_ascii_lowercase();
            take(&mut found, f, &|n| {
                n.split('.').next().is_some_and(|st| st.eq_ignore_ascii_case(&h))
            });
        }
        let own = paths::sanitize(&f.name).to_lowercase();
        if own.is_empty() || seen.get(&own).copied().unwrap_or(0) > 1 {
            continue;
        }
        take(&mut found, f, &|n| {
            let n = n.to_lowercase();
            n == own
                || n.strip_suffix(&own)
                    .is_some_and(|pre| pre.ends_with([' ', '_', '-', '.']))
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filename_cannot_vouch_for_different_bytes() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        s.download_root = root.path().to_string_lossy().into_owned();
        let mut post = crate::paths::tests::post();
        post.id = "778".into();
        post.files = vec![MediaFile {
            preview_only: false,
            alternates: vec![],
            url: "https://example.test/original.png".into(),
            name: "original.png".into(),
            kind: crate::sites::MediaKind::Image,
            thumb_url: None, thumbhash: None, sha256: None, md5: None,
            uploaded: None, size: None, width: None, height: None, duration_ms: None,
        }];
        let pp = paths::post_paths(&s, &post, "Someone");
        std::fs::create_dir_all(&pp.post_dir).unwrap();
        let expected = root.path().join("original.bin");
        std::fs::write(&expected, b"original").unwrap();
        let (sha, md5) = crate::download::hashes_of(&expected).unwrap();
        post.files[0].sha256 = Some(sha.clone());
        post.files[0].md5 = Some(md5);
        post.files[0].size = None;
        let path = pp.post_dir.join(paths::file_name(&s, &post, &post.files[0], 0, 1));
        let named_by_hash = pp.post_dir.join(format!("{sha}.png"));
        std::fs::write(&path, b"corrupted").unwrap();
        std::fs::write(&named_by_hash, b"also wrong").unwrap();
        let db = crate::db::Db::open(&root.path().join("test.db")).unwrap();
        let conn = db.conn().unwrap();
        let wanted = [(0, &post.files[0])];
        assert!(find(&conn, &s, &post, &pp, &wanted, &HashSet::new()).is_empty());
        std::fs::copy(expected, &named_by_hash).unwrap();
        let accepted = find(&conn, &s, &post, &pp, &wanted, &HashSet::new());
        assert_eq!(accepted[&post.files[0].url].0, named_by_hash);
        assert_eq!(std::fs::read(path).unwrap(), b"corrupted");
    }

    #[test]
    fn finds_files_under_other_names_and_folders() {
        let root = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        s.download_root = root.path().to_string_lossy().into_owned();
        let mut post = crate::paths::tests::post();
        post.id = "777".into();
        let f = |name: &str, url: &str, size: Option<i64>| {
            MediaFile {
                preview_only: false,
                alternates: vec![],
                url: url.into(),
                name: name.into(),
                kind: crate::sites::MediaKind::Image,
                thumb_url: None,
                thumbhash: None,
                sha256: None,
                md5: None,
                uploaded: None,
                size,
                width: None,
                height: None,
                duration_ms: None,
            }
        };
        post.files = vec![
            f("a.png", "u1", None),
            f("b.png", "u2", Some(3)),
            f("c.png", "u3", None),
            f("dup.png", "u4", None),
            f("dup.png", "u5", None),
        ];
        let pp = paths::post_paths(&s, &post, "Someone");
        // An older folder for the same post (another title), with files
        // named by an older pattern.
        let old = pp.creator_dir.join("2020-01-01 Old title [777]");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("1 a.png"), b"xx").unwrap();
        std::fs::write(old.join("b.png"), b"wrong size").unwrap();
        std::fs::write(old.join("dup.png"), b"xx").unwrap();
        std::fs::write(old.join("c.png.part"), b"xx").unwrap();
        let db = crate::db::Db::open(&root.path().join("test.db")).unwrap();
        let conn = db.conn().unwrap();
        let wanted: Vec<(usize, &MediaFile)> = post.files.iter().enumerate().collect();
        let got = find(&conn, &s, &post, &pp, &wanted, &HashSet::new());
        assert_eq!(got.keys().cloned().collect::<Vec<_>>(), vec!["u1".to_string()]);
    }
}

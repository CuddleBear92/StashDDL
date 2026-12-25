//! File-type filters for a creator's existing feed pages. No filesystem or
//! network requests: saved paths, cached post copies and extraction records.
use std::collections::HashMap;
use std::path::Path;

use r2d2_sqlite::rusqlite::params;
use serde::Serialize;

use crate::core::Core;
use crate::error::Result;
use crate::sites::{MediaKind, SiteId};

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatorPostFiles {
    kinds: Vec<&'static str>,
    incomplete: bool,
}

impl CreatorPostFiles {
    fn add(&mut self, kind: &'static str) {
        if !self.kinds.contains(&kind) {
            self.kinds.push(kind);
        }
    }
}

fn named_type(name: &str, hint: Option<MediaKind>) -> Option<&'static str> {
    let name = name.split(['?', '#']).next().unwrap_or(name);
    let path = Path::new(name);
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "gif" {
        return Some("gifs");
    }
    if crate::extract::is_archive(path) || matches!(ext.as_str(), "tar" | "gz" | "tgz" | "xz" | "bz2") {
        return Some("archives");
    }
    match MediaKind::from_name(name) {
        MediaKind::Image => Some("photos"),
        MediaKind::Video => Some("videos"),
        MediaKind::Audio | MediaKind::Archive => Some("other"), // e.g. PDF or PSD, not unpackable archives
        MediaKind::Other => match hint {
            Some(MediaKind::Image) => Some("photos"),
            Some(MediaKind::Video) => Some("videos"),
            Some(MediaKind::Audio) => Some("other"),
            _ if !ext.is_empty() => Some("other"),
            _ => None,
        },
    }
}

struct SavedFile {
    name: String,
    dest: String,
    folder: Option<String>,
    has_folder: bool,
    url: String,
    sha: Option<String>,
}

impl SavedFile {
    fn extracted(&self) -> bool {
        self.folder.is_some() && self.has_folder
    }

    fn matches(&self, url: &str, sha: Option<&str>) -> bool {
        // A refreshed archive may have another hash at the same URL. When
        // both hashes are known, the URL alone must not hide the new file.
        match (self.sha.as_deref(), sha) {
            (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => a.eq_ignore_ascii_case(b),
            _ => self.url.split('?').next() == url.split('?').next(),
        }
    }
}

impl Core {
    pub(crate) fn creator_post_files(
        &self, site: SiteId, service: &str, creator_id: &str, post_ids: &[String], merged: bool,
    ) -> Result<HashMap<String, CreatorPostFiles>> {
        let copies = if merged { self.creator_copies(site, service, creator_id) } else { vec![(site, creator_id.into())] };
        let conn = self.db.conn()?;
        let mut saved = conn.prepare_cached(
            "SELECT name, dest, extracted_to, extracted_missing_at IS NULL, url, sha256 FROM library_files
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4
               AND revision IS NULL AND (missing_at IS NULL OR (extracted_to IS NOT NULL AND extracted_missing_at IS NULL))",
        )?;
        let mut out = HashMap::new();
        for pid in post_ids {
            let mut meta = CreatorPostFiles::default();
            let mut found_post = false;
            let mut known_text = false;
            // Read extraction records of all included copies first. The
            // same archive can still appear in cached posts on any mirror.
            let mut local = Vec::new();
            for (copy, cid) in &copies {
                let files = saved.query_map(params![copy.as_str(), service, cid, pid], |r| {
                    Ok(SavedFile {
                        name: r.get(0)?, dest: r.get(1)?, folder: r.get(2)?,
                        has_folder: r.get(3)?, url: r.get(4)?, sha: r.get(5)?,
                    })
                })?;
                for file in files {
                    local.push(file?);
                }
            }
            let extracted = |url: &str, sha: Option<&str>| local.iter().any(|file| file.extracted() && file.matches(url, sha));
            for file in &local {
                if file.extracted() {
                    meta.add("extracted");
                    continue; // even if the original archive was kept
                }
                if file.folder.as_deref() == Some(file.dest.as_str()) {
                    continue; // no original to classify; the folder is not an attachment
                }
                let by_path = named_type(&file.dest, None);
                if let Some(kind) = by_path.filter(|k| *k != "other").or_else(|| named_type(&file.name, None)).or(by_path) {
                    if kind != "archives" || !extracted(&file.url, file.sha.as_deref()) {
                        meta.add(kind);
                    }
                } else {
                    meta.incomplete = true;
                }
            }
            for (copy, cid) in &copies {
                if let Some(post) = Self::cached_post_on(&conn, *copy, service, cid, pid)? {
                    found_post = true;
                    let external = !crate::external::post_links(&post).is_empty();
                    let incomplete = post.unlisted_files > 0 || post.preview.is_some() || external
                        || (post.files.is_empty() && (post.cover_url.is_some() || !post.is_detail));
                    meta.incomplete |= incomplete;
                    known_text |= !incomplete && post.files.is_empty();
                    for f in post.files {
                        let kind = named_type(&f.name, None).filter(|k| *k != "other")
                            .or_else(|| named_type(&f.url, None).filter(|k| *k != "other"))
                            .or_else(|| named_type(&f.name, Some(f.kind)))
                            .or_else(|| named_type(&f.url, Some(f.kind)));
                        if let Some(kind) = kind {
                            if kind != "archives" || !extracted(&f.url, f.sha256.as_deref()) {
                                meta.add(kind);
                            }
                        } else {
                            meta.incomplete = true;
                        }
                    }
                }
            }
            meta.incomplete |= !found_post;
            if known_text && meta.kinds.is_empty() && !meta.incomplete {
                meta.add("text");
            }
            out.insert(pid.clone(), meta);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_filters_distinguish_extraction_from_unextracted_attachments() {
        use crate::sites::{MediaFile, Post};
        use std::sync::Arc;

        let temp = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        let db = crate::db::Db::open(&temp.path().join("test.db")).unwrap();
        let mut settings = crate::settings::Settings::default();
        settings.disabled_sites.retain(|s| s != "pawchive" && s != "cumst");
        let core = Core::new(app.handle().clone(), db.clone(), Arc::new(crate::http::Http::new(db.clone()).unwrap()), settings, crate::storage::Dirs::for_test(temp.path()));
        let conn = db.conn().unwrap();

        let attachment = |url: &str, name: &str, hash: Option<&str>| MediaFile {
            url: url.into(), name: name.into(), kind: MediaKind::from_name(name),
            sha256: hash.map(str::to_string), preview_only: false, alternates: vec![],
            thumb_url: None, thumbhash: None, md5: None, uploaded: None, size: None, width: None, height: None, duration_ms: None,
        };
        let post = |site, creator: &str, id: &str, files: Vec<MediaFile>| Post {
            site, service: "patreon".into(), creator_id: creator.into(), creator_name: None,
            id: id.into(), title: "Fixture".into(), text: String::new(), html: None,
            published: 1, added: 1, edited: None, files, tags: vec![], is_detail: true,
            prev_id: None, next_id: None, cover_url: None, unlisted_files: 0, links: vec![],
            passwords: vec![], skipped: vec![], versions: vec![], auto_tags: None,
            embed: None, revisions: vec![], preview: None,
        };
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let extracted_url = "https://one.invalid/archive.zip";
        // Every case has an extracted record (except "missing", whose
        // extracted folder disappeared but original archive still exists).
        for (id, dest, folder, missing, hash) in [
            ("retained", "archive.zip", "folder", None, Some(a.as_str())),
            ("deleted", "folder", "folder", None, None),
            ("mixed", "folder", "folder", None, Some(a.as_str())),
            ("replaced", "folder", "folder", None, Some(a.as_str())),
            ("missing", "archive.zip", "folder", Some(5), Some(a.as_str())),
            ("merged", "folder", "folder", None, Some(a.as_str())),
        ] {
            conn.execute("INSERT INTO library_files (site,service,creator_id,post_id,url,dest,name,sha256,completed_at,extracted_to,extracted_missing_at)
                VALUES ('pawchive','patreon','paw',?1,?2,?3,'archive.zip',?4,1,?5,?6)",
                params![id, extracted_url, dest, hash, folder, missing]).unwrap();
        }
        conn.execute("INSERT INTO creator_links (site,service,creator_id,other_site,other_id,checked_at)
            VALUES ('pawchive','patreon','paw','cumst','cum',0)", []).unwrap();
        drop(conn);

        for (id, files) in [
            ("retained", vec![attachment(extracted_url,"archive.zip",Some(&a)), attachment("https://one.invalid/manual.pdf","manual.pdf",None)]),
            ("deleted", vec![attachment("https://one.invalid/archive.zip?signature=new","archive.zip",None)]),
            ("mixed", vec![attachment(extracted_url,"archive.zip",Some(&a)), attachment("https://one.invalid/other.zip","archive.zip",Some(&b))]),
            ("replaced", vec![attachment(extracted_url,"archive.zip",Some(&b))]),
            ("missing", vec![attachment(extracted_url,"archive.zip",Some(&a))]),
            ("merged", vec![attachment(extracted_url,"archive.zip",Some(&a))]),
        ] {
            core.store_post_data(&post(SiteId::Pawchive,"paw",id,files)).unwrap();
        }
        core.store_post_data(&post(SiteId::Cumst,"cum","merged",vec![attachment("https://two.invalid/another.zip","archive.zip",Some(&a))])).unwrap();
        let ids = ["retained","deleted","mixed","replaced","missing","merged"].map(str::to_string);
        let got = core.creator_post_files(SiteId::Pawchive,"patreon","paw",&ids,true).unwrap();
        let kinds = |id: &str| (got[id].kinds.contains(&"archives"), got[id].kinds.contains(&"extracted"));
        assert_eq!(kinds("retained"), (false,true));
        assert!(got["retained"].kinds.contains(&"other"));
        assert_eq!(kinds("deleted"), (false,true));
        assert_eq!(kinds("mixed"), (true,true));
        assert_eq!(kinds("replaced"), (true,true));
        assert_eq!(kinds("missing"), (true,false));
        assert_eq!(kinds("merged"), (false,true));
        let single = core.creator_post_files(SiteId::Cumst,"patreon","cum",&["merged".into()],false).unwrap();
        assert_eq!(single["merged"].kinds, vec!["archives"]);
    }

    #[test]
    fn file_types_distinguish_gif_archives_and_documents() {
        for (name, hint, want) in [
            ("file.GIF?download=1", Some(MediaKind::Image), Some("gifs")),
            ("still.webp", None, Some("photos")),
            ("asset", Some(MediaKind::Video), Some("videos")),
            ("folder.7z.004", None, Some("archives")),
            ("guide.pdf", Some(MediaKind::Archive), Some("other")),
            ("opaque", Some(MediaKind::Other), None),
        ] {
            assert_eq!(named_type(name, hint), want, "{name}");
        }
    }
}

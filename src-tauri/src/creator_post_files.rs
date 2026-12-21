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

impl Core {
    pub(crate) fn creator_post_files(
        &self, site: SiteId, service: &str, creator_id: &str, post_ids: &[String], merged: bool,
    ) -> Result<HashMap<String, CreatorPostFiles>> {
        let copies = if merged { self.creator_copies(site, service, creator_id) } else { vec![(site, creator_id.into())] };
        let conn = self.db.conn()?;
        let mut saved = conn.prepare_cached(
            "SELECT name, dest, extracted_to, extracted_missing_at IS NULL FROM library_files
             WHERE site = ?1 AND service = ?2 AND creator_id = ?3 AND post_id = ?4
               AND missing_at IS NULL AND revision IS NULL",
        )?;
        let mut out = HashMap::new();
        for pid in post_ids {
            let mut meta = CreatorPostFiles::default();
            let mut found_post = false;
            let mut known_text = false;
            for (copy, cid) in &copies {
                let files = saved.query_map(params![copy.as_str(), service, cid, pid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, bool>(3)?))
                })?;
                for file in files {
                    let (name, dest, folder, has_folder) = file?;
                    if let Some(folder) = folder.as_deref() {
                        if has_folder {
                            meta.add("extracted");
                            meta.add("archives");
                        }
                        if folder == dest {
                            continue; // no original to classify; the folder is not an attachment
                        }
                    }
                    let by_path = named_type(&dest, None);
                    if let Some(kind) = by_path.filter(|k| *k != "other").or_else(|| named_type(&name, None)).or(by_path) {
                        meta.add(kind);
                    } else {
                        meta.incomplete = true;
                    }
                }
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
                            meta.add(kind);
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

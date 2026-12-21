//! Explicit, reviewed cleanup of generated archives only.
use std::{collections::HashSet, path::Path};

use super::{safe_pack_name, sha256_file, Manifest, FORMAT, MANIFEST_V2, PACK_V2};
use crate::{
    boorus::Booru,
    error::{Error, Result},
};

#[derive(Default, serde::Serialize)]
pub struct ArchiveCleanup {
    pub files: Vec<String>,
    pub bytes: u64,
    pub skipped: usize,
}

fn generated_hash(name: &str) -> Option<&str> {
    let (site, hash) = name
        .strip_prefix("v2-")?
        .strip_suffix(".7z")?
        .rsplit_once('-')?;
    let b = Booru::parse(site)?;
    (b.key() == site
        && b.def().group.is_none()
        && hash.len() == 64
        && hash
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
    .then_some(hash)
}

fn extend_protection(keep: &mut HashSet<String>, manifest: &Manifest) -> Result<()> {
    if manifest.format != FORMAT
        || manifest.version != PACK_V2
        || !manifest
            .packs
            .iter()
            .any(|p| p.booru.is_none() && !p.files.is_empty())
    {
        return Err(Error::other(
            "Archive cleanup needs a non-empty V2 manifest.",
        ));
    }
    for f in manifest.packs.iter().flat_map(|p| &p.files) {
        if !safe_pack_name(&f.file) {
            return Err(Error::other(
                "Archive cleanup found an invalid manifest filename.",
            ));
        }
        keep.insert(f.file.to_ascii_lowercase());
    }
    Ok(())
}

pub(super) fn run(
    dir: &Path,
    published: &[Manifest],
    approved: Option<Vec<String>>,
) -> Result<ArchiveCleanup> {
    let local = std::fs::read(dir.join(MANIFEST_V2)).map_err(|e| {
        Error::other(format!(
            "Could not read the selected folder's {MANIFEST_V2}: {e}"
        ))
    })?;
    let local: Manifest = serde_json::from_slice(&local)?;
    let mut keep = HashSet::new();
    extend_protection(&mut keep, &local)?;
    for manifest in published {
        extend_protection(&mut keep, manifest)?;
    }

    let approved = approved.map(|files| files.into_iter().collect::<HashSet<_>>());
    let mut out = ArchiveCleanup::default();
    // Collect entries before making any changes: a failed directory scan must
    // not produce a partially applied cleanup with no report.
    let entries = std::fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    for entry in entries {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(hash) = generated_hash(&name) else {
            continue;
        };
        if keep.contains(&name) || approved.as_ref().is_some_and(|list| !list.contains(&name)) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if approved.is_some() {
            // Full hash verification is deferred until confirmation. A moved,
            // changed, or unverified file is never deleted.
            if !sha256_file(&path).is_ok_and(|actual| actual == hash)
                || std::fs::remove_file(&path).is_err()
            {
                continue;
            }
        }
        out.files.push(name);
        out.bytes = out.bytes.saturating_add(meta.len());
    }
    out.files.sort_unstable();
    if let Some(approved) = approved {
        out.skipped = approved.len().saturating_sub(out.files.len());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::booru_share::{PackFile, PackInfo};
    use std::fs;

    fn archive(dir: &Path, text: &str) -> String {
        let temp = dir.join("temp");
        fs::write(&temp, text).unwrap();
        let name = format!("v2-danbooru-{}.7z", sha256_file(&temp).unwrap());
        fs::rename(temp, dir.join(&name)).unwrap();
        name
    }
    fn manifest(names: &[&str]) -> Manifest {
        Manifest {
            format: FORMAT.into(),
            version: PACK_V2,
            exported: 1,
            packs: vec![PackInfo {
                booru: None,
                label: "Every booru".into(),
                posts: names.len(),
                tags: 0,
                media_counts: None,
                hash_counts: None,
                files: names
                    .iter()
                    .map(|name| PackFile {
                        file: (*name).into(),
                        bytes: 1,
                        sha256: String::new(),
                        posts: 1,
                        content: None,
                    })
                    .collect(),
                fill: Vec::new(),
            }],
        }
    }

    #[test]
    fn preview_is_read_only_and_cleanup_rechecks_both_manifests() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        let local = archive(dir, "local");
        let live = archive(dir, "live");
        let legacy = archive(dir, "legacy");
        let old = archive(dir, "old");
        let soon_live = archive(dir, "soon live");
        let corrupt = archive(dir, "corrupt");
        fs::write(dir.join(&corrupt), "changed contents").unwrap();
        let unrelated = "all-1.7z";
        fs::write(dir.join(unrelated), "leave me alone").unwrap();
        let partial = format!("{old}.part");
        fs::write(dir.join(&partial), "do not touch").unwrap();
        fs::write(
            dir.join(MANIFEST_V2),
            serde_json::to_vec(&manifest(&[&local])).unwrap(),
        )
        .unwrap();
        let published = [manifest(&[&live]), manifest(&[&legacy])];
        let preview = run(dir, &published, None).unwrap();
        assert_eq!(preview.files.len(), 3);
        assert!(dir.join(&old).exists());

        // The live manifest changed after preview, and another file was added.
        let not_reviewed = archive(dir, "new candidate");
        let published = [manifest(&[&live, &soon_live]), manifest(&[&legacy])];
        let result = run(dir, &published, Some(preview.files)).unwrap();
        assert_eq!(result.files, [old.clone()]);
        assert_eq!(result.skipped, 2);
        assert!(!dir.join(&old).exists());
        for keep in [
            &local,
            &live,
            &legacy,
            &soon_live,
            &corrupt,
            &not_reviewed,
            unrelated,
            &partial,
        ] {
            assert!(dir.join(keep).exists(), "{keep}");
        }
        assert!(run(dir, &[manifest(&[&live]), manifest(&[])], None).is_err());
    }
}

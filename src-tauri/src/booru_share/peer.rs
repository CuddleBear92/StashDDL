//! Offline peer packs are data only. Never trust transport metadata or extract
//! archive paths to disk. The published importer keeps its separate policy.
use super::{PackMeta, Row, FORMAT, PACK_V2};
use crate::{
    boorus::Booru,
    error::{Error, Result},
};
use sevenz_rust2::{ArchiveReader, Password};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, Cursor, Read},
    path::Path,
};

const MIB: u64 = 1024 * 1024;
const PACK_LIMIT: u64 = 48_000_000;
const META_LIMIT: u64 = 2 * MIB;
const TAGS_LIMIT: u64 = 96 * MIB;
const POSTS_LIMIT: u64 = 256 * MIB;
const DECODER_KIB: usize = 128 * 1024;
const ROW_LIMIT: usize = 500_000;
const MAX_TAGS_PER_POST: usize = 2048;
const MAX_TAG_LENGTH: usize = 4096;
// Accept more short tags without increasing the old per-post tag byte ceiling.
const MAX_TAG_BYTES_PER_POST: usize = 1024 * MAX_TAG_LENGTH;

fn entry_limit(name: &str) -> Option<u64> {
    match name {
        "pack.json" => Some(META_LIMIT),
        "tags.txt" => Some(TAGS_LIMIT),
        "posts.tsv" => Some(POSTS_LIMIT),
        _ => None,
    }
}

fn bad(message: &str) -> Error {
    Error::other(format!("Can't import this offline Booru cache: {message}"))
}

fn read_entries(path: &Path) -> Result<HashMap<String, Vec<u8>>> {
    if !path
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("7z"))
    {
        return Err(bad("choose a V2 .7z cache archive"));
    }
    let metadata = path.metadata()?;
    if !metadata.is_file() || !(1..=PACK_LIMIT).contains(&metadata.len()) {
        return Err(bad("expected a regular archive no larger than 48 MB"));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(PACK_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > PACK_LIMIT {
        return Err(bad("archive grew beyond 48 MB"));
    }
    let mut archive =
        ArchiveReader::new_with_memory_limit(Cursor::new(bytes), Password::empty(), DECODER_KIB)
            .map_err(|e| bad(&e.to_string()))?;
    archive.set_thread_count(1);
    let header = archive.archive();
    if header.files.len() != 3 || header.blocks.len() > 3 {
        return Err(bad("expected pack.json, tags.txt and posts.tsv only"));
    }
    let mut names = HashSet::new();
    for entry in &header.files {
        let Some(limit) = entry_limit(entry.name()) else {
            return Err(bad("unexpected archive entry"));
        };
        if entry.is_directory()
            || entry.is_anti_item()
            || !names.insert(entry.name())
            || entry.size() > limit
        {
            return Err(bad("duplicate, invalid or oversized archive entry"));
        }
    }
    if header
        .blocks
        .iter()
        .fold(0u64, |n, b| n.saturating_add(b.get_unpack_size()))
        > META_LIMIT + TAGS_LIMIT + POSTS_LIMIT
    {
        return Err(bad("archive expands beyond the offline import limit"));
    }
    let mut entries = HashMap::new();
    archive
        .for_each_entries(|entry, reader| {
            let declared = entry.size();
            let mut data = Vec::new();
            reader.take(declared + 1).read_to_end(&mut data)?;
            if data.len() as u64 != declared {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unpacked entry size does not match",
                )
                .into());
            }
            entries.insert(entry.name().to_owned(), data);
            Ok(true)
        })
        .map_err(|e| bad(&e.to_string()))?;
    if entries.len() != 3 {
        return Err(bad("archive entries are incomplete"));
    }
    Ok(entries)
}

#[derive(serde::Deserialize)]
struct PeerMeta {
    format: String,
    version: u32,
    booru: Option<String>,
}

pub(super) struct PeerPack {
    pub(super) meta: PackMeta,
    tags: String,
    posts: String,
}

pub(super) fn read(path: &Path) -> Result<PeerPack> {
    let mut entries = read_entries(path)?;
    let peer: PeerMeta = serde_json::from_slice(
        &entries
            .remove("pack.json")
            .ok_or_else(|| bad("missing pack.json"))?,
    )?;
    if peer.format != FORMAT || peer.version != PACK_V2 {
        return Err(bad("only V2 shared cache packs can be imported offline"));
    }
    // Ignore peer cursor, pattern and timestamp fields during deserialization.
    let meta = PackMeta {
        format: peer.format,
        version: peer.version,
        booru: peer.booru,
        exported: 0,
        fill: Vec::new(),
        urls: Vec::new(),
    };
    let tags = String::from_utf8(
        entries
            .remove("tags.txt")
            .ok_or_else(|| bad("missing tags.txt"))?,
    )
    .map_err(|_| bad("tag dictionary is not valid UTF-8"))?;
    let posts = String::from_utf8(
        entries
            .remove("posts.tsv")
            .ok_or_else(|| bad("missing posts.tsv"))?,
    )
    .map_err(|_| bad("post table is not valid UTF-8"))?;
    Ok(PeerPack { meta, tags, posts })
}

impl PeerPack {
    /// Borrow decompressed text and expand only one post's tags at a time.
    /// The caller commits only after all rows have been verified and added.
    pub(super) fn rows(&self) -> Result<impl Iterator<Item = Result<Row>> + '_> {
        let sites: HashMap<_, _> = Booru::all()
            .iter()
            .copied()
            .filter(|b| b.def().group.is_none())
            .map(|b| (b.key(), b))
            .collect();
        if self
            .meta
            .booru
            .as_deref()
            .is_some_and(|key| !sites.contains_key(key))
        {
            return Err(bad("unknown cache site"));
        }
        let mut dictionary = Vec::new();
        for tag in self.tags.lines() {
            if dictionary.len() == 1_000_000
                || tag.len() > MAX_TAG_LENGTH
                || tag.chars().any(char::is_control)
            {
                return Err(bad("tag dictionary exceeds import limits"));
            }
            dictionary.push(tag);
        }
        let mut seen = HashSet::new();
        let dimension = |value: &str| -> Result<Option<i64>> {
            if value.is_empty() || value == "0" {
                return Ok(None);
            }
            value
                .parse::<i64>()
                .ok()
                .filter(|n| (1..=i32::MAX.into()).contains(n))
                .map(Some)
                .ok_or_else(|| bad("invalid image dimensions"))
        };
        let mut lines = self
            .posts
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .peekable();
        if lines.peek().is_none() {
            return Err(bad("archive has no posts"));
        }
        Ok(lines.enumerate().map(move |(n, line)| {
            if n >= ROW_LIMIT {
                return Err(bad("an archive may contain at most 500,000 posts"));
            }
            let mut fields = line.splitn(7, '\t');
            let [Some(key), Some(id), Some(md5), Some(_url), Some(width), Some(height), Some(tag_ids)] =
                std::array::from_fn(|_| fields.next()) else { return Err(bad("incomplete post row")); };
            let Some(&site) = sites.get(key) else { return Err(bad("unknown post site")); };
            if self.meta.booru.as_deref().is_some_and(|expected| key != expected)
                || id.len() > 64 || !site.valid_post_id(id) || !seen.insert((key,id))
            {
                return Err(bad("invalid, duplicate or mismatched post ID"));
            }
            if !md5.is_empty() && (md5.len() != 32 || !md5.bytes().all(|b| b.is_ascii_hexdigit())) {
                return Err(bad("invalid post MD5"));
            }
            let mut tags = Vec::new();
            let mut tag_bytes = 0;
            for index in tag_ids.split(',').filter(|_| !tag_ids.is_empty()) {
                let Some(&tag) = index.parse::<usize>().ok().and_then(|i| dictionary.get(i)) else {
                    return Err(bad("invalid tag reference"));
                };
                if tags.len() == MAX_TAGS_PER_POST {
                    return Err(bad("a post has more than 2,048 tags"));
                }
                tag_bytes += tag.len();
                if tag_bytes > MAX_TAG_BYTES_PER_POST {
                    return Err(bad("a post has more than 4 MiB of tag text"));
                }
                tags.push(tag.to_owned());
            }
            Ok(Row { booru: key.to_owned(), id: id.to_owned(), md5: md5.to_owned(), file_url: String::new(),
                width: dimension(width)?, height: dimension(height)?, tags })
        }))
    }
}

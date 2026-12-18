//! Files of a post that aren't worth downloading:
//!
//! - **Lower resolutions**: animators often post the same video in several
//!   resolutions, e.g. `Scene (1080) Artist.mp4` and `Scene (4K) Artist.mp4`.
//!   Files whose names differ only by a resolution are one video; only the
//!   highest resolution is kept. Names must match exactly apart from the
//!   resolution (ignoring case, brackets and separators), with the same file
//!   type. Different scenes (`Scene Alt (4K)`) stay
//!   apart, and so do files whose known lengths differ.
//! - **Preview GIFs** (per creator, when switched on): some creators upload a
//!   small low-framerate GIF of each animation next to the real video.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::sites::{MediaFile, MediaKind};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SkippedFile {
    pub url: String,
    pub reason: String,
    /// For a file a twin rule skipped (with "merge" on): the other
    /// version's URL. Skipped files whose twins are one file (the same
    /// file on two hosts) are shown as one file too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub twin: Option<String>,
}

static RES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^a-z0-9])(8k|6k|5k|4k|2k|uhd|qhd|wqhd|fhd|full ?hd|hd|sd|(\d{3,4})[pi]|\d{3,4}x(\d{3,4})|(360|480|540|576|720|900|1080|1440|1600|2160|2880|4320))(?:$|[^a-z0-9])",
    )
    .unwrap()
});

/// (height, label, the name without the resolution) for a name that has one.
pub fn resolution(name: &str) -> Option<(u32, String, String)> {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let c = RES.captures_iter(stem).last()?;
    let token = c.get(1)?;
    let t = token.as_str().to_ascii_lowercase().replace(' ', "");
    let height = match t.as_str() {
        "8k" => 4320,
        "6k" => 3160,
        "5k" => 2880,
        "4k" | "uhd" => 2160,
        "2k" | "qhd" | "wqhd" => 1440,
        "fhd" | "fullhd" => 1080,
        "hd" => 720,
        "sd" => 480,
        _ => c
            .get(2)
            .or_else(|| c.get(3))
            .or_else(|| c.get(4))
            .and_then(|m| m.as_str().parse().ok())?,
    };
    if !(240..=4320).contains(&height) {
        return None;
    }
    let rest = format!("{} {}", &stem[..token.start()], &stem[token.end()..]);
    let key: String = rest
        .to_lowercase()
        .replace("()", " ")
        .replace("[]", " ")
        .chars()
        .map(|ch| if ch.is_alphanumeric() { ch } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // The file type is part of it: only names that are the same apart from
    // the resolution count as one video.
    Some((
        height,
        token.as_str().to_string(),
        format!("{key}.{}", ext.to_ascii_lowercase()),
    ))
}

fn is_gif(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".gif")
}

/// Files of a post to leave out, with why.
pub fn skipped(files: &[MediaFile], lower_res: bool, preview_gifs: bool) -> Vec<SkippedFile> {
    let mut out = Vec::new();
    if lower_res {
        let mut groups: HashMap<String, Vec<(usize, u32, String)>> = HashMap::new();
        for (i, f) in files.iter().enumerate() {
            if f.kind != MediaKind::Video {
                continue;
            }
            if let Some((h, label, key)) = resolution(&f.name) {
                groups.entry(key).or_default().push((i, h, label));
            }
        }
        for members in groups.values().filter(|m| m.len() > 1) {
            let &(best_i, best_h, ref best_label) = members.iter().max_by_key(|m| m.1).unwrap();
            let best = &files[best_i];
            for &(i, h, _) in members {
                if h >= best_h {
                    continue;
                }
                // Known lengths that differ: not the same video after all.
                let f = &files[i];
                if let (Some(a), Some(b)) = (f.duration_ms, best.duration_ms) {
                    if (a - b).abs() > 2_000 {
                        continue;
                    }
                }
                out.push(SkippedFile {
                    url: f.url.clone(),
                    reason: format!(
                        "Lower resolution: the same video is here in {best_label} (“{}”)",
                        best.name
                    ),
                    twin: None,
                });
            }
        }
    }
    if preview_gifs {
        let has_video = files
            .iter()
            .any(|f| f.kind == MediaKind::Video && !is_gif(&f.name));
        for f in files {
            // Only GIFs uploaded to the site itself; a GIF on MEGA etc. is
            // a real file.
            if has_video && is_gif(&f.name) && crate::external::detect(&f.url).is_none() {
                out.push(SkippedFile {
                    url: f.url.clone(),
                    reason: "Preview GIF (skipped for this creator; downloaded if the video fails)".into(),
                    twin: None,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, url: &str) -> MediaFile {
        MediaFile {
            preview_only: false,
            url: url.into(),
            alternates: vec![],
            name: name.into(),
            kind: MediaKind::from_name(name),
            thumb_url: None,
            thumbhash: None,
            sha256: None,
            md5: None,
            uploaded: None,
            size: None,
            width: None,
            height: None,
            duration_ms: None,
        }
    }

    #[test]
    fn reads_resolutions() {
        let r = |n: &str| resolution(n).map(|(h, _, k)| (h, k));
        assert_eq!(
            r("Bunnii OHare 045 (4K) EVILBAKA.mp4"),
            Some((2160, "bunnii ohare 045 evilbaka.mp4".into()))
        );
        assert_eq!(
            r("Bunnii OHare 045 (1080) EVILBAKA.mp4"),
            Some((1080, "bunnii ohare 045 evilbaka.mp4".into()))
        );
        assert_eq!(
            r("Bunnii OHare 045 Alt (1080) EVILBAKA.mp4").unwrap().1,
            "bunnii ohare 045 alt evilbaka.mp4"
        );
        assert_eq!(r("loop_2160p.mp4"), Some((2160, "loop.mp4".into())));
        assert_eq!(r("loop_720p.mp4"), Some((720, "loop.mp4".into())));
        assert_eq!(r("Loop - 1440p60.mp4"), None);
        assert_eq!(r("loop [5K].mp4").unwrap().0, 2880);
        assert_eq!(r("loop 1920x1080.mp4"), Some((1080, "loop.mp4".into())));
        assert_eq!(r("scene [UHD].webm").unwrap().0, 2160);
        // "045" and "2024" aren't resolutions.
        assert_eq!(r("Bunnii OHare 045 EVILBAKA.mp4"), None);
        assert_eq!(r("render 2024.mp4"), None);
    }

    #[test]
    fn keeps_the_highest_resolution_of_each_scene() {
        let files = vec![
            file("evilbaka_045.gif", "https://n1.pawchive.pw/data/a.gif"),
            file(
                "Bunnii OHare 045 Alt (1080) EVILBAKA.mp4",
                "https://mega.nz/1",
            ),
            file("Bunnii OHare 045 (1080) EVILBAKA.mp4", "https://mega.nz/2"),
            file(
                "Bunnii OHare 045 Alt (4K) EVILBAKA.mp4",
                "https://mega.nz/3",
            ),
            file("Bunnii OHare 045 (4K) EVILBAKA.mp4", "https://mega.nz/4"),
        ];
        let mut urls: Vec<String> = skipped(&files, true, false)
            .into_iter()
            .map(|s| s.url)
            .collect();
        urls.sort();
        assert_eq!(urls, vec!["https://mega.nz/1", "https://mega.nz/2"]);
        // Plus the preview GIF when that's switched on for the creator.
        let s = skipped(&files, true, true);
        assert_eq!(s.len(), 3);
        assert!(s.iter().any(|x| x.url.ends_with("a.gif")));
        // Nothing when switched off.
        assert!(skipped(&files, false, false).is_empty());
        // Names that differ by more than the resolution are kept.
        let other = vec![
            file("Loop (1080) v2.mp4", "x1"),
            file("Loop (4K).mp4", "x2"),
            file("Loop (720p).webm", "x3"),
            file("Loop (720p).mp4", "x4"),
        ];
        let s: Vec<String> = skipped(&other, true, false)
            .into_iter()
            .map(|s| s.url)
            .collect();
        assert_eq!(s, vec!["x4"]);
    }

    #[test]
    fn different_lengths_are_different_videos() {
        let mut a = file("Loop (1080).mp4", "u1");
        let mut b = file("Loop (4K).mp4", "u2");
        a.duration_ms = Some(10_000);
        b.duration_ms = Some(30_000);
        assert!(skipped(&[a.clone(), b.clone()], true, false).is_empty());
        b.duration_ms = Some(10_500);
        assert_eq!(skipped(&[a, b], true, false).len(), 1);
    }

    #[test]
    fn a_gif_only_post_keeps_its_gif() {
        let files = vec![file("loop.gif", "https://n1.pawchive.pw/data/a.gif")];
        assert!(skipped(&files, true, true).is_empty());
    }
}

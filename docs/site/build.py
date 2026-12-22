#!/usr/bin/env python3
"""Build the dependency-free The Argonaut showcase from repository assets and release metadata."""
import argparse
from html import escape
import json
from pathlib import Path
import re
import shutil
from urllib.parse import quote

import cache_page

REPO = "https://github.com/The-Nautilus-Society/Argonaut"
GALLERY = (
    ("all-sites-creators.png", "Browse creators", "Search and switch among creator sources."),
    ("creator-page.png", "Creator pages", "Follow creators, review posts, and queue downloads."),
    ("booru-search.png", "Booru search", "Find posts across enabled Boorus and cached results."),
    ("downloads.png", "Download queue", "See progress and manage active or queued files."),
    ("settings.png", "Settings and backups", "Control the client and review the database layout."),
    ("optimization.png", "Database maintenance", "Back up and optimize a database with visible progress."),
)
VERSION_TAG = re.compile(r"v[0-9]+\.[0-9]+\.[0-9]+")
PLATFORMS = (
    ("Windows", ("-setup.exe", ".msi", "-portable.zip")),
    ("macOS", (".dmg", ".app.tar.gz")),
    ("Linux", (".appimage", ".deb", ".rpm")),
)


def load(path):
    return json.loads(path.read_text()) if path else None


def release_tag(release, prerelease):
    if not isinstance(release, dict) or release.get("draft") is not False or release.get("prerelease") is not prerelease:
        return None
    tag = release.get("tag_name")
    return tag if isinstance(tag, str) and VERSION_TAG.fullmatch(tag) else None


def release_card(release, prerelease):
    channel = "Testing" if prerelease else "Stable"
    tag = release_tag(release, prerelease)
    summary = ("Newer features before they reach stable." if prerelease else "Recommended for everyday use.")
    if not tag:
        return f'<article class="card"><p class="eyebrow">{channel}</p><h3>Not currently listed</h3><p>{summary}</p><a class="release-link" href="{REPO}/releases">Browse releases</a></article>'
    assets = release.get("assets")
    names = [x["name"] for x in assets if isinstance(x, dict) and isinstance(x.get("name"), str)
             and x.get("state") == "uploaded" and "/" not in x["name"] and "\\" not in x["name"]] if isinstance(assets, list) else []
    links = []
    for platform, extensions in PLATFORMS:
        name = next((name for suffix in extensions for name in names if name.lower().endswith(suffix)), None)
        if name:
            link = f"{REPO}/releases/download/{quote(tag, safe='')}/{quote(name, safe='')}"
            links.append(f'<a class="button" href="{escape(link, quote=True)}" aria-label="{channel} {tag} for {platform}">{platform} ↓</a>')
    packages = '<div class="download-list">' + "".join(links) + "</div>" if links else ""
    return (f'<article class="card"><p class="eyebrow">{channel}</p><h3>{tag}</h3><p>{summary}</p>'
            f'{packages}<a class="release-link" href="{REPO}/releases/tag/{tag}">Release notes and all files</a></article>')


def gallery_shot(file, label, description, hero=False):
    image = f"assets/screenshots/{file}"
    lazy = "" if hero else ' loading="lazy"'
    return (f'<figure class="shot{" hero-shot" if hero else ""}"><a href="{image}">'
            f'<img alt="{escape(label, quote=True)}" src="{image}"{lazy} decoding="async"></a>'
            f'<figcaption><strong>{escape(label)}</strong> {escape(description)}</figcaption></figure>')


def build(root, output, stable, releases, cache_manifest=None):
    source = root / "docs/site"
    output.mkdir(parents=True, exist_ok=True)
    assets = output / "assets"
    assets.mkdir(exist_ok=True)
    shutil.copyfile(root / "src/assets/mascot/waiting.webp", assets / "argonaut-mascot.webp")
    shutil.copyfile(source / "argonaut-logo.webp", assets / "argonaut-logo.webp")
    shutil.copyfile(source / "site.css", output / "site.css")
    (output / ".nojekyll").touch()
    testing = next((release for release in releases if release_tag(release, True)), None)
    markup = (source / "index.html").read_text().replace(
        "<!-- RELEASE_CARDS -->", release_card(stable, False) + release_card(testing, True))
    # Home is part of the refreshed, public-safe demo set. Do not show older
    # README screenshots on branches that have not added that set.
    screenshot_source = root / "docs/screenshots"
    home = screenshot_source / "home.png"
    if home.is_file():
        shot_assets = assets / "screenshots"
        shot_assets.mkdir(exist_ok=True)
        shutil.copyfile(home, shot_assets / home.name)
        markup = markup.replace("<!-- HERO_SCREEN -->", '<section class="wrap" aria-label="App preview">' +
                                gallery_shot(home.name, "The Argonaut Home", "See your library, downloads, and app activity at a glance.", True) + "</section>")
        shots = []
        for file, label, description in GALLERY:
            if (screenshot_source / file).is_file():
                shutil.copyfile(screenshot_source / file, shot_assets / file)
                shots.append(gallery_shot(file, label, description))
        if shots:
            markup = markup.replace("<!-- NAV_GALLERY -->", '<a href="#screenshots">Screenshots</a>')
            markup = markup.replace("<!-- GALLERY -->",
                '<section class="wrap section" id="screenshots" aria-labelledby="gallery-title">'
                '<p class="eyebrow">A look inside</p><h2 id="gallery-title">Meet the app.</h2>'
                '<p class="section-note">Screenshots use a demo library and sample artwork.</p>'
                '<div class="grid gallery">' + "".join(shots) + "</div></section>")
    (output / "index.html").write_text(markup)
    cache = output / "cache"
    cache.mkdir(exist_ok=True)
    cache_markup = (source / "cache.html").read_text().replace(
        "<!-- CACHE_SNAPSHOT -->", cache_page.render(cache_page.read_snapshot(cache_manifest)))
    if 'href="#screenshots"' in markup:
        cache_markup = cache_markup.replace("<!-- NAV_GALLERY -->", '<a href="../#screenshots">Screenshots</a>')
    (cache / "index.html").write_text(cache_markup)
    shutil.copyfile(source / "cache-sort.js", cache / "sort.js")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--stable", type=Path, help="GitHub /releases/latest JSON")
    parser.add_argument("--releases", type=Path, help="GitHub /releases list JSON")
    parser.add_argument("--cache-manifest", type=Path, help="Local V2 manifest fixture (defaults to the published feed)")
    args = parser.parse_args()
    releases = load(args.releases)
    if releases is not None and not isinstance(releases, list):
        parser.error("--releases must contain a JSON array")
    build(args.root, args.output, load(args.stable), releases or [], args.cache_manifest)


if __name__ == "__main__":
    main()

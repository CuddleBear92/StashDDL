"""Render only aggregate statistics from the accepted public V2 cache manifest."""
from datetime import datetime, timezone
from html import escape
import json
import sys
from urllib.error import URLError
from urllib.request import urlopen

REPO = "https://github.com/The-Nautilus-Society/Argonaut-Cache"
MANIFEST = "https://raw.githubusercontent.com/The-Nautilus-Society/Argonaut-Cache/main/booru-cache/manifest-v2.json"
MAX_BYTES = 4 * 1024 * 1024
MISSING = "Not published"
MEDIA = ("images", "videos", "gifs", "unknown")
COLUMNS = ("Site", "Posts", "Unique files (MD5)", "Posts without MD5", "Archives", "Compressed size",
           "Images", "Videos", "GIFs", "Unknown media type")


def count(value):
    # Reject bool and out-of-range values; browser sorting must remain exact.
    if type(value) is not int or not 0 <= value <= 2**53 - 1:
        raise ValueError("invalid count")
    return value


def pack_stats(pack):
    posts = count(pack["posts"])
    files = {archive["file"]: (count(archive["bytes"]), count(archive["posts"])) for archive in pack["files"]}
    if len(files) != len(pack["files"]) or sum(n for _, n in files.values()) != posts:
        raise ValueError("inconsistent archive counts")
    hashes = pack.get("hashCounts")
    hash_counts = (None, None) if hashes is None else (
        count(hashes["uniqueFiles"]), count(hashes["postsWithoutMd5"]))
    if hashes is not None and sum(hash_counts) > posts:
        raise ValueError("inconsistent hash counts")
    media = pack.get("mediaCounts")
    media_counts = (None,) * len(MEDIA) if media is None else tuple(count(media[key]) for key in MEDIA)
    if media is not None and sum(media_counts) != posts:
        raise ValueError("inconsistent media counts")
    return (posts, *hash_counts, len(files), sum(size for size, _ in files.values()), *media_counts), files


def manifest_stats(manifest):
    if manifest["format"] != "stashddl-booru-cache" or manifest["version"] != 2:
        raise ValueError("not a V2 cache manifest")
    published = datetime.fromtimestamp(count(manifest["exported"]), timezone.utc)
    total = None
    sites, archives = {}, {}
    for pack in manifest["packs"]:
        key = pack["booru"]
        row, files = pack_stats(pack)
        if key is None and total is None:
            total, all_files = row, files
        elif isinstance(key, str) and key and key not in sites and not archives.keys() & files.keys():
            label = pack["label"]
            if not isinstance(label, str) or not 0 < len(label) <= 100:
                raise ValueError("invalid site name")
            sites[key] = label, row
            archives.update(files)
        else:
            raise ValueError("duplicate or invalid site")
    if total is None or all_files != archives:
        raise ValueError("aggregate must reference exactly the same archives as the site packs")
    # Sites partition the post rows. Missing-MD5 and media post counts are
    # additive when every site's field is known. Distinct MD5 files are not:
    # they may overlap across sites and require the exact published recount.
    total = list(total)
    rows = [row for _, row in sites.values()]
    for column in (2, 5, 6, 7, 8):
        if total[column] is None and rows and all(row[column] is not None for row in rows):
            total[column] = sum(row[column] for row in rows)
    return published, tuple(total), sorted(sites.values(), key=lambda site: site[0].casefold())


def read_snapshot(path=None):
    try:
        if path:
            stream = path.open("rb")
        else:
            # No API token, workflow artifacts, archive downloads, or browser calls.
            stream = urlopen(MANIFEST, timeout=10)
        with stream:
            data = stream.read(MAX_BYTES + 1)
        if len(data) > MAX_BYTES:
            raise ValueError("manifest exceeds size limit")
        return manifest_stats(json.loads(data))
    except (OSError, URLError, ValueError, TypeError, KeyError, AttributeError, OverflowError) as exc:
        print(f"Cache snapshot unavailable ({type(exc).__name__}).", file=sys.stderr)
        return None


def number(value):
    return MISSING if value is None else f"{value:,}"


def size(value):
    unit, scale = ("GiB", 2**30) if value >= 2**30 else ("MiB", 2**20) if value >= 2**20 else ("KiB", 2**10) if value >= 2**10 else ("B", 1)
    amount = f"{value / scale:,.2f}" if scale > 1 else number(value)
    return f'<span title="{number(value)} bytes">{amount} {unit}</span>'


def render_row(label, stats):
    cells = [f'<th scope="row" data-sort="{escape(label, quote=True)}">{escape(label)}</th>']
    for i, value in enumerate(stats):
        key = "" if value is None else str(value)
        cells.append(f'<td data-sort="{key}">{size(value) if i == 4 else number(value)}</td>')
    return "<tr>" + "".join(cells) + "</tr>"


def render(snapshot):
    if snapshot is None:
        return ('<section class="card" aria-labelledby="unavailable"><h2 id="unavailable">Cache statistics unavailable</h2>'
                '<p>The published snapshot could not be read during this site build. Check the cache repository or try again later.</p></section>')

    published, total, sites = snapshot
    posts, unique, without_md5, archives, compressed, *_ = total
    metrics = (
        ("Cached posts", number(posts)), ("Sites covered", number(len(sites))),
        ("Compressed size", size(compressed)), ("Archives", number(archives)),
        ("Unique files (MD5)", number(unique)), ("Posts without usable MD5", number(without_md5)),
    )
    cards = "".join(f'<div class="card"><dt>{label}</dt><dd>{value}</dd></div>' for label, value in metrics)
    headers = "".join(f'<th scope="col">{label}</th>' for label in COLUMNS)
    rows = "".join(render_row(label, stats) for label, stats in sites)

    return f"""
    <p class="section-note">Published <time datetime="{published.isoformat()}">{published:%d %b %Y, %H:%M UTC}</time></p>
    <dl class="grid cache-metrics">{cards}</dl>
    <section class="section" aria-labelledby="sites-title">
      <h2 id="sites-title">By site</h2>
      <p id="table-note" class="section-note">Booru cache archives contain post metadata, not downloaded media. Counts describe this snapshot, not the full site. Media classes count posts. The overall unique-file total is reported only when the publisher deduplicated MD5s across all sites.</p>
      <div class="cache-table" tabindex="0" role="region" aria-label="Per-site statistics, scroll for more columns">
        <table id="cache-stats" aria-describedby="table-note">
          <caption class="sr-only">Published Booru cache statistics by site</caption>
          <thead><tr>{headers}</tr></thead>
          <tbody class="cache-total">{render_row("Everything", total)}</tbody>
          <tbody id="cache-sites">{rows}</tbody>
        </table>
      </div>
    </section>
    <script src="sort.js" defer></script>
    """

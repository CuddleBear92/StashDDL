# Boorus

The Argonaut looks downloaded images and videos up on boorus by their MD5 hash,
then keeps the booru posts' links and tags. It also finds each creator on the
boorus and shows their posts there on the creator page. This is issue 22.

## Based on gallery-dl 1.32.22

The booru support is The Argonaut's own Rust code. It was written against
**gallery-dl 1.32.22** (checked 2026-12-10), which was the reference for the
API calls, auth, tag kinds and post-page reading. The version is also recorded
in `src-tauri/data/boorus.json` under `basedOn`. The gallery-dl files used:

| The Argonaut family | gallery-dl extractor |
| --- | --- |
| `danbooru` | `gallery_dl/extractor/danbooru.py` |
| `gelbooru` | `gallery_dl/extractor/gelbooru.py`, `gelbooru_v02.py` |
| `e621` | `gallery_dl/extractor/e621.py` |
| `moebooru` | `gallery_dl/extractor/moebooru.py` |
| `shimmie` | `gallery_dl/extractor/shimmie2.py` |
| `rule34us` | `gallery_dl/extractor/rule34us.py` |
| `rule34xyz` | `gallery_dl/extractor/rule34xyz.py` |
| `sankaku` | `gallery_dl/extractor/sankaku.py`, `idolcomplex.py` |
| `gelbooru01` | `gallery_dl/extractor/gelbooru_v01.py` |

The boorus by family:

* `danbooru`: Danbooru, Safebooru (Danbooru), Bleachbooru, ATFBooru
  (booru.allthefallen.moe). Bleachbooru sits behind Cloudflare's browser
  check and ATFBooru behind its own verification page. Both turned away
  requests from a server on 2026-12-11 and were added untested; whether they
  answer the app depends on the address it asks from.
* `gelbooru`: Gelbooru, Rule34.xxx, Safebooru.org, TBIB, Xbooru. TBIB's API
  leaves out the file and thumbnail links, so they are built from `directory`
  and `image`.
* `e621`: e621, e926
* `moebooru`: Yande.re, Konachan, Sakugabooru. Lolibooru was removed on
  2026-12-10: lolibooru.moe resets every TLS connection and doesn't load in a
  browser either. Add it back here and in `boorus.json` if it returns.
* `shimmie`: Rule34Hentai and Paheal (rule34.paheal.net). They have no API, so its pages are read instead:
  * `/post/list/md5=X/1` goes to the post page, or answers 404 when there is
    no match.
  * The post page has the tags (with no kinds), the file and the rating.
  * Each thumbnail on a post list has the post's id, tags, size, type and MD5.
    The file is at `/_images/<md5>/<id>.<ext>`.
  * Paheal's theme differs (checked against its pages, December 2026): each
    thumbnail's title is `tags / WxH[, N.Ns] // size // ext / date`, its
    picture is on r34t.paheal.net, and its "File Only" link is the file on
    paheal-cdn.net, named by its MD5 without an extension. The extension rides
    in the URL's fragment (`#.jpg`), which isn't sent. A post page's tags are in
    the media block's `data-tags`. The `ui-tnc-agreed=true` cookie skips its
    terms page. Logging in works as on other Shimmie2 sites.
  * There is no post count. The artist search is a tag of that name that has
    posts.
  * Logging in (Settings) posts the user name and password once to
    `/user_admin/login` and keeps only the `shm_user`/`shm_session` cookies.
    Without a login, `rating:explicit` finds nothing. The session is tied to
    the address the login came from, so it can need a new login.
* `rule34us`: Rule34.us. It has no API either:
  * A list page (`index.php?r=posts/index&q=...`) has each post's id, MD5,
    tags (no kinds) and thumbnail, but not the file. Pages are 42 posts, and
    the next page searches `id:<lowest id`. An MD5 lookup searches `md5:X`.
  * The post page (`index.php?r=posts/view&id=N`) has the file, the size and
    the tags with kinds. A download reads it first, then fetches the file, so
    search results show only the thumbnail until they're downloaded.
* `rule34xyz`: Rule34.xyz. Search is a POST to `/api/v2/post/search/root`
  (60 a page, with a cursor), and `/api/v2/post/<id>` has the tags with kinds.
  Files are `posts/<id/1000>/<id>/<id>.<format>` on its CDN. It gives no MD5 or
  SHA-256, so there's no MD5 lookup; the hashes are filled in after a
  download. A download reads the post first to save its tags.
* `sankaku`: Sankaku Channel and Idol Complex. They share one JSON API, on
  `sankakuapi.com` and `i.sankakuapi.com`, which wants
  `Accept: application/vnd.sankaku.api+json;v=2`:
  * Search is `/v2/posts/keyset?tags=…`, which pages by `meta.next`. One post
    by MD5 or id is `/v2/posts?tags=md5:X` or `id_range:<id>`.
  * Post ids are letters and digits, not numbers, so follow syncs order
    posts by their `created_at` time.
  * Posts carry the MD5 and the tags with their kinds. Type 1 is the artist
    on Sankaku and the idol (model) on Idol Complex; both become `creator:`.
  * File links are signed and expire within about an hour, so a download
    looks the post up again first.
  * Guests get no file for posts flagged `contentious_content`. Logging in
    (Settings) posts the user name and password once to `/auth/token` and
    keeps only the bearer token; `/users/me` checks it.
  * The count of a single-tag search is that tag's `total_post_count`, read
    from the first post of the search (the tag search matches loosely).

When a booru breaks, compare these files between 1.32.22 and the newest
gallery-dl, then bring the change over and update `basedOn`.

## Where things are

* **`src-tauri/data/boorus.json`** holds everything that is data. That means
  the boorus themselves (key, name, host and other hosts, API host, pacing,
  whether an account is needed, account hints, `mediaHosts` where its pictures
  are when that isn't the booru's own host or a subdomain of it). Per API
  family it also holds the post URL, the post-URL pattern, the search page
  (`searchUrl`), how tag kinds map to Hydrus namespaces, and the ratings. It's built into the app, so a change ships with the next
  build.
* **`src-tauri/src/boorus.rs`** holds the code per API family:
  * `lookup_md5` asks the booru for a file.
  * `search_posts` lists a search's posts a page at a time; `post_count`
    counts them; `artist_tag` checks that a name is an artist there.
  * `parse_danbooru`, `parse_gelbooru`, `parse_e621` and `parse_moebooru`
    read the answers.
  * `html_tag_kinds` and `xml_tag_kinds` read tag kinds from post pages and
    tag APIs.
  * The rest handles pacing, the Hydrus check, storage and the background
    lookup.
* **`src/components/Boorus.tsx`** is the Settings group, the post page
  section, and the creator page's booru circles and gallery. It takes the list of boorus from the backend, so a new booru shows
  up there without any change.

## Creators on the boorus

On a creator page, each booru that's on gets a circle after the sites and
services, with the number of the creator's posts there under it. Clicking it
lists those posts in place of the site's, loaded from the booru page by page.
The search used per creator and booru is kept in `booru_creators` and found
in this order:

1. A search set by hand on the creator page (kept until cleared).
2. The artist tag of the creator's own files found on that booru.
3. The artist tag their files have on another booru, if this booru has it as
   an artist (Danbooru and e621 also match their artists' other names).
4. The creator's names (`some name` becomes `some_name`, then `somename`), if
   the booru has one as an artist.

It's looked for again after 90 days (a creator missing from a booru rarely
turns up there later), or with "Check again". Boorus without the creator's
posts are hidden from the row; "+N" shows them, to type a search by hand.

Pictures from the boorus (thumbnails, the viewer, downloads) are fetched by
the app with the booru as Referer and the User-Agent it wants
(`Booru::file_request`, see below); thumbnails four at a time per booru. The viewer always shows the original file (`file_url`), never a
sample.

### Downloads

"Download all" (or a post's ⬇) queues the posts' original files in the
normal download queue, as files of the creator: post id
`booru-<booru>-<post id>`, checked against the booru's MD5 so a smaller copy
is never kept. They download to `Boorus/incoming/` in the download folder and
are then kept once, by SHA-256, Hydrus style:
`Boorus/f<first two>/<sha256>.<ext>`. A file the library already has (from a
site, or another booru post) isn't kept again; the booru post points at that
file instead. Each booru is a download source of its own (`booru-<key>`, two
files at a time). Before any download (booru or site), the hash the
booru or site gave (MD5, SHA-256, or the SHA-256 in a Kemono-style path) is
checked against the library: a file already on disk is linked to the post
(`record_duplicate`) and never fetched again, so it shows in the post and on
the Downloaded page with no second copy. Booru posts already downloaded
themselves, or on the blacklist (`booru_blocked`, ⛔ on a post), are left out;
blacklisting a queued post takes it out of the queue.

A downloaded post shows its file from disk (thumbnail and viewer); posts
are matched to library files by MD5, so a file downloaded from a site shows
as downloaded on the boorus too.

Danbooru and e621 get the app's own User-Agent (their Cloudflare turns away
a browser one that doesn't act like a browser); the other boorus a browser
one, as gallery-dl does.

### The post index, by hash

Every booru post the app sees (a creator's gallery page, "Download all", a
follow check, the background lookup) is kept in `booru_posts`: tags,
sources, links, `hidden`, preview and sample links, the booru's MD5, and the
SHA-256 once a copy is downloaded or matched. That's the one place booru tags
come from. The lookup of downloaded files (the post page's section) matches it
by MD5 or SHA-256, and asks a booru only about files the index doesn't
already place there (`booru_checks.via = 'index'`). Each post keeps its
booru post id and URL, for opening and refreshing it.

`booru_creator_posts` notes which posts came from a creator's saved search.
When a search has been gone through to its end, `booru_creators.indexed_at`
is set (cleared when the search changes).

### Rings, Booru follow and the Downloaded page

- Each booru circle has a ring: posts of the search downloaded (on disk, by
  MD5 or SHA-256) out of the ones that can be (with a file, not blacklisted).
  Until the search has been listed to its end, the booru's own count is the
  total. The ring turns pink when everything is downloaded.
- "Booru" under Follow follows the creator on all of their boorus with a
  saved search. The followed creators are checked on the same schedule as
  site follows (`sync_booru_follows` in the scheduler). The follow keeps, per
  booru, the newest post id when followed (`booru_follows.since`); newer
  posts are queued. With "Also download all existing posts", `since` is
  empty and everything is queued. The count is downloaded of downloadable
  across the boorus; taken-down posts aren't counted.
- Downloaded has its own Boorus tab (`LibraryQuery.boorus = "only"`; Posts
  uses `"no"`): one card per file, filtered by booru (`booru:<key>`), and one
  viewer that goes through every listed file (loading the next page near the
  end).
- Downloaded lists each booru download as its own card, with the file from
  disk. A site post with the same file (by MD5 or SHA-256) gives the card its
  title and a link to that post; the booru gallery shows the same link.

### All boorus (merged)

The ✱ circle (shown when the creator is on two or more boorus) lists all of
their boorus as one: `booru_creator_merged` asks each booru for a page side
by side (the cursor is a JSON map of each booru's next page; `null`: ended),
takes the posts in turn, and shows each file once by MD5 (`merge_pages`).
The other boorus' posts of the same file are kept as `also` (small icons on
the card). A booru that fails or rests is left out of that page and asked
again with the next. "Download all from every booru" queues each booru's
search; downloads of the same MD5 don't run side by side (the picker skips a
queued download whose MD5 is being fetched), so the later ones link to the
first file instead of fetching it.

### Browse (sidebar → Boorus)

`/boorus` searches the boorus by tags: every booru that is on
(`booru_browse` with no booru: side by side, merged by `merge_pages`, each
file once) or one picked in the dropdown. Results are kept in the post index
(no creator link) and listed like a creator's gallery (`list_posts`); only
the global tag blacklist counts. `queue_booru_browse` files each post under
the creator whose saved booru search (`booru_creators.search`, on that
booru) is one of its tags, with or without the namespace; otherwise under
service `booru` with the search as the creator id and name. Downloads links
those back to `/boorus?q=…`.

### My creators

`managed_creators` also lists creators followed only on the boorus
(`booru_follows`), and gives each row its `account_group`, its boorus with a
search (with progress) and `booru_followed`. The page merges rows of the same
account group (linked accounts: one person) into one, adding up the stats;
the Boorus column shows each booru as a small ringed icon (pink: in sync)
and "B" when followed there. "Booru followed" filters to those.

### Blacklists (by file)

- ⛔ blacklists the file, not the booru post id: `booru_blocked.md5` holds
  the post's MD5 (from the index), and every check matches
  `(booru, post_id)` or that MD5, so the same file is blocked on every
  booru. Blocking also takes queued downloads of that MD5 (from any booru)
  out of the queue; unblocking anywhere unblocks it everywhere.
- Tag blacklist: `BooruSettings.blocked_tags` (Settings → Boorus, for every
  creator) plus `booru_blocked_tags` (per creator, from Rules → Booru tag
  blacklist). `TagBlacklist::hit_file` checks the post's tags and the tags of
  every indexed booru post with the same MD5 (`posts_by_hash`). Tags match
  with or without their namespace, case-insensitively, spaces as `_`. Matching
  posts aren't queued (`BooruQueued.tag_blocked`) and show "Blocked by tag".

### Background cache fill and load sharing

- Settings → Boorus → "Fill the booru cache in the background" (off by
  default; `BooruSettings.cache_fill`): `booru_fill.rs` pages through My
  creators' booru searches (`booru_creators.search`), then each booru's
  whole gallery (search ""), one page per booru every 10–15 s (random), and
  not while that booru has files downloading or is resting. Progress is in
  `booru_fill` (booru, search, cursor, done_at, pages); a search listed to
  its end is checked again from the top after a week, using the last
  observed checkpoint instead of stopping at the first cached result.
- **Configure…** beside background fill chooses which enabled sites the
  crawler may contact. The default is all enabled sites; turn that off to
  pick individual sites. Removing a site from the list keeps its cached
  posts and its place in the crawl. This setting does not change shared
  cache following, normal browsing, or background hash verification.
- Page caps: Danbooru and e621 page by post id (`b<id>`), rule34.us by
  `id:<`, Sankaku by its keyset cursor: those keep their own cursor.
  Gelbooru and Moebooru (`id:<N`) and Shimmie (`id<N`) page by number, which
  is capped, so each page is the first page of "search below the lowest id
  seen". rule34.xyz and booru.org boards use their own cursor and stop at
  their cap. Splitting by `rating:` isn't needed with id ranges.
- Tags come with the lists on every booru but rule34.xyz (tags only on the
  post page), and are kept (`save_post`) whether the post is downloaded or
  not.
- Downloads (with "share download load" on): a booru file whose booru is
  busy or full comes from another booru that's on and has the same MD5 in
  the cache, with fewer files running (`other_booru_copy` in download.rs).
  Cache only: no request is made to find a copy. Not used as the other
  copy: Sankaku (links expire), rule34.us and booru.org boards (file read
  from the post page). The download keeps its own post, folder and tags;
  `downloads.via` names the booru, and a failed copy goes back to the
  queue for its own booru.


#### Background catch-up and bounded gap checks

The background crawler keeps its historical cursor separate from its catch-up
checkpoint. Catch-up saves each page and its continuation together. Cached
posts from imports or individual lookups never stand in for the last observed
head. Existing caches with no local checkpoint establish one with up to three
pages, rather than rescanning old history automatically.

Numeric ID adapters continue past the previous head with a 2,048-ID overlap.
A range check uses the same idle pace, is inclusive, and accepts at most 10,000
IDs on sites with a descending ID-bound listing. It visits the site listing
rather than requesting each missing ID, and cannot distinguish deleted, hidden,
or genuinely unused IDs. Unsupported sites do not offer an ID range check.
Opaque keyset catch-up checks for the exact old head and persists the native
continuation, even across long runs. Page-number/offset catch-up is best effort:
listings can shift. If it cannot find the old head within 25 pages (or before the
end), it retains that checkpoint and reports unverified coverage. Custom sort
or ID-filtered searches do not use automatic catch-up. Provider request limits,
visibility filters, ordering and omissions still apply.

**Review cache gaps…** lists uncached numeric ranges between cached IDs on
one site. It reads the local post-ID index, not the network, and does not
infer what lies before the first or after the last cached ID. Reading a
range does not prove those posts exist. Open **Search** to query the
specific site when its range syntax is known. Danbooru and its Safebooru
use [the documented ID-range syntax](https://safebooru.donmai.us/wiki_pages/help:cheatsheet);
e621 and e926 use the equivalent [ID metatag parser](https://github.com/e621ng/glutamate/blob/master/app/logical/tag_query.rb).
On sites that support audits, **Add to queue** checks a range before
older queued ranges and the regular fill. It uses the same site pacing,
keeps earlier jobs' cursors, and survives a restart. Use **Check older ID
range** to enter a smaller section of a gap longer than 10,000 IDs.

### Shared cache packs

- **Settings → Boorus → Shared booru cache → Export for sharing** writes
  `manifest-v2.json` and immutable `v2-<booru>-<sha256>.7z` files. Use
  the same folder on subsequent exports: fixed 500,000-ID ranges per site
  keep older files stable, and the exporter verifies and reuses unchanged archives.
  "Every booru" references those same files rather than storing a second
  copy. Shards split further if needed to stay at or below 48 MB, below
  GitHub's warning threshold. The activity panel shows the current site
  and export stage.
- Each archive keeps its own tag dictionary. Recognized MD5 filenames can
  be reconstructed from their original host, reusable directory pattern and
  extension. New V2 exports omit other direct URLs, including expiring ones
  from Sankaku and Idol Complex. The client resolves missing URLs by site and
  post ID when opening or downloading the file. The local cache is unchanged.
  Downloads' SHA-256s, Hydrus-only posts and booru.org boards are not exported.
- Publish the V2 manifest and its new files together in `booru-cache/`.
  For a pull request, choose a single site's contribution in the exporter.
  It reads the published manifest, changes only that site, and rebuilds
  **Every booru**. Import any missing published archives for that site before
  exporting. Keep the other sites' files and previously referenced files for
  in-flight downloads. The build and CI workflows ignore archive-only commits.
- To tidy your checkout, choose **Review old archives…**. The **After export**
  preference defaults to keeping old archives. It can open a review or, after
  a one-time confirmation, remove obsolete archives automatically following
  a successful export. Both modes check the local and live manifests and
  remove only verified archives neither references. If the live manifest
  can't be verified, cleanup does nothing. Run it again after the new
  manifest is published to see newly obsolete archives.
  GitHub Desktop shows tracked deletions; The Argonaut does not commit or publish
  them. Give in-flight imports time to finish before pushing deletions.
- The last export is recorded locally by archive SHA-256. Identical archives
  count as in sync without reimporting them. Settings shows whether the
  published archive hashes differ from the last export.
- **Import .7z offline…** adds post metadata from one or more trusted V2
  archives without live requests. It leaves local values intact and ignores
  peer file URLs and fill cursors. It does not follow a site or mark a
  published pack in sync. Failed archives don't undo successful imports.
- Published import verifies each file's SHA-256 and skips files already installed.
  Local values win; shared data only fills missing fields. Fill cursors
  are imported only after all selected files are available, and don't
  overwrite local progress. Removing a row from a pack does not delete a
  cached local row.
- Follow a site in **Shared booru cache** to check for published updates
  while The Argonaut is running and fetch just the archives that are missing.
  Following is off by default, respects the app-wide network pause, and
  does not scrape the site or download media. Unfollowing keeps the posts
  you already imported. The green **In sync** check refers to the published
  pack, not how much of the live site has been indexed.
- New exports include counts of images (excluding GIFs), GIFs, videos and
  unknown types in the manifest. The exporter counts from the original
  URLs without requesting any media. These are counts of cached posts,
  not unique files. Older manifests still work and show no breakdown.
  Re-exporting to the same folder can add the counts without repacking
  unchanged archives.

### Testing compact database copies

**Optimize database** under Settings → Updates & log restarts into offline
maintenance. A large, unoptimized database may also show a one-time offer.
The ordinary client and background jobs do not start until maintenance ends.
It saves a dated backup under Database backups, builds and checks a private
compact copy, and replaces the database only when that work succeeds.
The screen shows the current phase, measured progress, and a phase ETA
where there is enough information. Allow several hours for large caches
and free space for up to four database sizes plus 256 MiB. Keep the backup
if you may need to return to an older build. No automatic conversion is
performed, and files on disk are not moved.

**Settings → Updates & log → Database backups → Save compact database
copy…** exports a new SQLite file without changing the running database.
Repeated Booru permalink and media URL prefixes, suffixes and hash
sharding layouts are stored once; only exact layouts are packed. Signed,
custom and unrecognized URLs remain plain text. Booru browsing, download
sharing and pack export read the reconstructed URLs. The tag dictionary
keeps the exact order and duplicates while storing each name once.
Autocomplete uses precomputed counts, and new tags in a compact copy are
packed as they are saved. If a Booru hash is
corrected, its old links are expanded before they could use the wrong hash.

Use the copy only with this or a newer build, ideally in a separate
portable test folder with the normal app closed. Never share it: like
regular backups, it includes credentials and local paths. To go back to
an older build after testing, export a **legacy database copy** from the
newer build; the original database is also unchanged. The pilot compacts
the snapshot, not the live cache. Later additions can be compacted by
exporting a fresh copy.

## Planned

- Hydrus hash cache, in the same way: fill a local cache of the hashes
  (SHA-256, and MD5 where Hydrus has it) of the files in the Hydrus clients,
  slowly in the background and off by default, so "Hydrus has it already"
  checks and the library's Hydrus counts are answered locally without
  asking the client per file. Hydrus can be asked harder than the websites
  (it's the user's own), but paged and paced all the same.

## Accounts and hidden posts

- Danbooru-family boorus: Settings → Boorus reads the signed-in account from
  `/profile.json` (`level_string`, `tag_query_limit`, `statement_timeout`) and
  shows it. Nothing is set by hand. Gold and above see censored tags, have no
  tag limit per search, and get 5000 pages and a 9s search timeout. The page
  cap doesn't matter here: searches page by `b<id>` cursors.
- A Danbooru post with no `file_url` carries `hidden`, which keeps three cases
  apart: `banned` (taken down at the artist's request or by a DMCA notice; no
  level shows it), `deleted`, and `level` (the account's level is too low, as
  with censored tags). The gallery shows "Taken down", "Deleted" or "Hidden".

### booru.org boards (`gelbooru01`)

booru.org hosts thousands of small boorus on Gelbooru Beta 0.1, each at
`booru.org/{name}/` (also `{name}.booru.org`). They aren't in `boorus.json`.
`src-tauri/data/booru_org.json` lists the boards from booru.org/top as
`[name, title ("" when it's the name), images, nsfw]`. It was scraped on
2026-12-11: 2962 boards, with the empty ones left out. Settings → Boorus →
"Manage booru.org boards" turns boards on, and boards that aren't listed can
be typed in. The names are kept in `boorus.booruOrg`.

* `register_boards` adds a booru keyed `borg-{name}` for each board, at start
  and when settings are saved. `Booru::all()` reads a registry that starts
  with the catalog and grows; it never shrinks while running.
  `Booru::parse("borg-x")` registers the board when it isn't there, so saved
  posts of a board that was taken out still read.
* There's no API. Lists are `index.php?page=post&s=list&tags=…&pid={offset}`,
  20 to a page, and `tags=all` when nothing is searched. Each thumbnail's
  title holds the post's tags and its `rating:`. The file, size, source and
  rating are on the post page, which is read before downloading, as for
  rule34.us. Counts use the last page's `pid` plus that page's posts.
* Files are named by SHA-1, and there is no MD5 search, so the boards take no
  part in looking up downloaded files. Tags have no kinds, so a creator's
  name counts as their tag when a search for it finds posts.
* To refresh the directory, read the 16 pages of
  `https://booru.org/top?top_boorus[page]=N` (200 boards each) and keep each
  board's name, title, image count and NSFW mark.

## Common changes

* **Add a booru of a known family**, for example another Moebooru or Gelbooru
  0.2 site (gallery-dl lists them in each extractor's `update({...})` table):
  add one entry under `boorus` in `boorus.json`, run the tests, and add its
  host to `live_tests.rs` if it answers without an account.
* **A booru's tags lose their kinds, or a new kind appears**: change the
  family's map in `boorus.json`. In those maps:
  * `""` keeps the tag without a namespace.
  * `null` drops the tag.
  * A kind the map doesn't list stays without a namespace.
* **A booru changes its API answer**: fix that family's `parse_*` in
  `boorus.rs`, and add the new answer shape to the `answers_become_posts`
  test. When e621 moved to `files` and flat tags, both shapes were kept.
* **Never rename a booru's `key`.** Keys are stored in the database
  (`booru_checks`, `booru_posts`) and in users' settings. Add a new key
  instead.

## Checking

```bash
cd src-tauri && cargo test --lib boorus
```

This checks `boorus.json` itself: every family exists, keys are unique, and
each booru's post URLs are recognized. It also runs the parsers on sample
answers.

```bash
cd src-tauri && cargo test --lib booru_md5_lookups -- --ignored --nocapture
```

This asks the real boorus for known posts. `booru_search_uncounted` pages
through a search on the boorus that give no count (Rule34Hentai, TBIB,
Xbooru, Sakugabooru). Gelbooru and Rule34.xxx are left
out because they need an account. It prints each post's tags, so missing
namespaces show at a glance.

-- StashDDL schema. Statements are idempotent; migrations append below with
-- a bump of `PRAGMA user_version` in db.rs.

CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- Hourly download measurements (sparse; no invented data before tracking).
CREATE TABLE IF NOT EXISTS download_history_hours (
    hour INTEGER PRIMARY KEY,
    bytes INTEGER NOT NULL,
    files INTEGER NOT NULL,
    seconds INTEGER NOT NULL
);

-- Session cookies per site (from the site's own login endpoint).
CREATE TABLE IF NOT EXISTS accounts (
    site         TEXT PRIMARY KEY,
    username     TEXT NOT NULL,
    cookies      TEXT NOT NULL,
    logged_in_at INTEGER NOT NULL
);

-- Creator directory. Kemono-family sites publish their whole creator list, so
-- this is a full local mirror that makes search instant. For cum.st it only
-- holds creators the user has seen.
CREATE TABLE IF NOT EXISTS creators (
    rowid            INTEGER PRIMARY KEY,
    site             TEXT NOT NULL,
    service          TEXT NOT NULL,
    id               TEXT NOT NULL,
    name             TEXT NOT NULL,
    display_name     TEXT,
    indexed          INTEGER NOT NULL DEFAULT 0,
    updated          INTEGER NOT NULL DEFAULT 0,
    favorited        INTEGER NOT NULL DEFAULT 0,
    post_count       INTEGER,
    avatar_thumbhash TEXT,
    UNIQUE (site, service, id)
);
CREATE INDEX IF NOT EXISTS creators_site_fav ON creators (site, favorited DESC);
CREATE INDEX IF NOT EXISTS creators_site_upd ON creators (site, updated DESC);
CREATE INDEX IF NOT EXISTS creators_site_idx ON creators (site, indexed DESC);
CREATE INDEX IF NOT EXISTS creators_site_name ON creators (site, name COLLATE NOCASE);
CREATE INDEX IF NOT EXISTS creators_id ON creators (id);

-- Trigram FTS gives fast substring search on names.
CREATE VIRTUAL TABLE IF NOT EXISTS creators_fts USING fts5 (
    name, display_name,
    content = 'creators', content_rowid = 'rowid', tokenize = 'trigram'
);
CREATE TRIGGER IF NOT EXISTS creators_ai AFTER INSERT ON creators BEGIN
    INSERT INTO creators_fts (rowid, name, display_name) VALUES (new.rowid, new.name, new.display_name);
END;
CREATE TRIGGER IF NOT EXISTS creators_ad AFTER DELETE ON creators BEGIN
    INSERT INTO creators_fts (creators_fts, rowid, name, display_name) VALUES ('delete', old.rowid, old.name, old.display_name);
END;
CREATE TRIGGER IF NOT EXISTS creators_au AFTER UPDATE ON creators
    WHEN old.name IS NOT new.name OR old.display_name IS NOT new.display_name BEGIN
    INSERT INTO creators_fts (creators_fts, rowid, name, display_name) VALUES ('delete', old.rowid, old.name, old.display_name);
    INSERT INTO creators_fts (rowid, name, display_name) VALUES (new.rowid, new.name, new.display_name);
END;

-- Normalised posts seen through the API (offline cache + sync bookkeeping).
CREATE TABLE IF NOT EXISTS posts (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    id         TEXT NOT NULL,
    title      TEXT,
    published  INTEGER NOT NULL DEFAULT 0,
    has_detail INTEGER NOT NULL DEFAULT 0,
    data       TEXT NOT NULL,
    fetched_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id, id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS posts_by_creator ON posts (site, service, creator_id, published DESC);
-- A pasted platform link: the post by its id, whatever the creator.
CREATE INDEX IF NOT EXISTS posts_by_id ON posts (service, id);

-- When a creator's whole post list was last read into `posts`, and the
-- creator's "updated" time then. While that time hasn't changed, the stored
-- list is complete and is used instead of reading every page again.
CREATE TABLE IF NOT EXISTS creator_sync (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    updated    INTEGER NOT NULL,
    full_at    INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

-- Posts that were handed to the downloader (or baselined when following with
-- "only new posts"). Sync stops paging once it reaches posts listed here.
CREATE TABLE IF NOT EXISTS handled_posts (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    handled_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id, post_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS subscriptions (
    site            TEXT NOT NULL,
    service         TEXT NOT NULL,
    creator_id      TEXT NOT NULL,
    name            TEXT NOT NULL,
    enabled         INTEGER NOT NULL DEFAULT 1,
    auto_download   INTEGER NOT NULL DEFAULT 1,
    created_at      INTEGER NOT NULL,
    last_checked    INTEGER NOT NULL DEFAULT 0,
    last_new_at     INTEGER NOT NULL DEFAULT 0,
    last_new_count  INTEGER NOT NULL DEFAULT 0,
    last_error      TEXT,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS downloads (
    id              INTEGER PRIMARY KEY,
    site            TEXT NOT NULL,
    service         TEXT NOT NULL,
    creator_id      TEXT NOT NULL,
    creator_name    TEXT NOT NULL,
    post_id         TEXT NOT NULL,
    post_title      TEXT,
    url             TEXT NOT NULL,
    dest            TEXT NOT NULL UNIQUE,
    name            TEXT NOT NULL,
    sha256          TEXT,
    total_bytes     INTEGER,
    done_bytes      INTEGER NOT NULL DEFAULT 0,
    status          TEXT NOT NULL DEFAULT 'queued', -- queued|active|paused|done|failed
    error           TEXT,
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER NOT NULL DEFAULT 0,
    priority        INTEGER NOT NULL DEFAULT 0,
    preserve_existing INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS downloads_queue ON downloads (status, priority DESC, id);
CREATE TABLE IF NOT EXISTS archive_download_requests (
    download_id INTEGER PRIMARY KEY REFERENCES downloads(id) ON DELETE CASCADE,
    staging TEXT
);
CREATE INDEX IF NOT EXISTS downloads_post ON downloads (site, service, creator_id, post_id);
CREATE INDEX IF NOT EXISTS downloads_platform_post ON downloads (service, post_id, status);

-- Raw API response cache (stale-while-offline).
CREATE TABLE IF NOT EXISTS http_cache (
    key        TEXT PRIMARY KEY,
    body       BLOB NOT NULL,
    fetched_at INTEGER NOT NULL
) WITHOUT ROWID;

-- Creators hidden everywhere (search, feeds) and never followed.
CREATE TABLE IF NOT EXISTS blacklist (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    name       TEXT NOT NULL,
    added_at   INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

-- The library: every file that finished downloading and passed its checks.
-- Independent of the download queue, so clearing the queue never forgets
-- what is on disk. Rows whose file was deleted are ignored when read.
CREATE TABLE IF NOT EXISTS library_files (
    id           INTEGER PRIMARY KEY,
    site         TEXT NOT NULL,
    service      TEXT NOT NULL,
    creator_id   TEXT NOT NULL,
    post_id      TEXT NOT NULL,
    url          TEXT NOT NULL,
    dest         TEXT NOT NULL,
    name         TEXT NOT NULL,
    sha256       TEXT,
    size         INTEGER,
    completed_at INTEGER NOT NULL,
    UNIQUE (site, service, creator_id, post_id, url)
);
CREATE INDEX IF NOT EXISTS library_files_post ON library_files (site, service, creator_id, post_id);
CREATE INDEX IF NOT EXISTS library_files_dest ON library_files (dest);

-- Historical download proof for the contents identified by this SHA-256.
-- This is not a claim about what is currently on disk.
CREATE TABLE IF NOT EXISTS download_hash_checks (
    sha256          BLOB PRIMARY KEY CHECK (length(sha256) = 32),
    sha_verified_at INTEGER,
    md5_verified_at INTEGER,
    CHECK (sha_verified_at IS NOT NULL OR md5_verified_at IS NOT NULL)
) WITHOUT ROWID;

-- Only hashes affected by a deletion/replacement need thumbnail cleanup.
CREATE TABLE IF NOT EXISTS library_thumb_gc (
    sha256    TEXT PRIMARY KEY,
    retry_at  INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS library_thumb_gc_due ON library_thumb_gc (retry_at);

CREATE TRIGGER IF NOT EXISTS library_thumb_gc_delete
AFTER DELETE ON library_files
WHEN length(OLD.sha256) = 64
BEGIN
    INSERT INTO library_thumb_gc (sha256, retry_at) VALUES (lower(OLD.sha256), unixepoch() + 300)
    ON CONFLICT(sha256) DO UPDATE SET retry_at = excluded.retry_at;
END;

CREATE TRIGGER IF NOT EXISTS library_thumb_gc_replace_hash
AFTER UPDATE OF sha256 ON library_files
WHEN length(OLD.sha256) = 64 AND lower(OLD.sha256) IS NOT lower(NEW.sha256)
BEGIN
    INSERT INTO library_thumb_gc (sha256, retry_at) VALUES (lower(OLD.sha256), unixepoch() + 300)
    ON CONFLICT(sha256) DO UPDATE SET retry_at = excluded.retry_at;
END;

-- Files that came out of an extracted archive (a library file), with their
-- hashes, so loose files the creator posted elsewhere can be matched to the
-- archive that bundles them. Matching is by sha256 against library_files.
CREATE TABLE IF NOT EXISTS archive_files (
    archive_id INTEGER NOT NULL,
    rel_path   TEXT NOT NULL,
    size       INTEGER NOT NULL,
    sha256     TEXT NOT NULL,
    mtime_ns   INTEGER,
    md5        TEXT,
    PRIMARY KEY (archive_id, rel_path)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS archive_files_sha ON archive_files (sha256);

CREATE TRIGGER IF NOT EXISTS archive_thumb_gc_member_delete
AFTER DELETE ON archive_files
WHEN length(OLD.sha256) = 64
BEGIN
    INSERT INTO library_thumb_gc (sha256, retry_at) VALUES (lower(OLD.sha256), unixepoch() + 300)
    ON CONFLICT(sha256) DO UPDATE SET retry_at = excluded.retry_at;
END;

CREATE TRIGGER IF NOT EXISTS archive_thumb_gc_archive_delete
AFTER DELETE ON library_files
BEGIN
    INSERT INTO library_thumb_gc (sha256, retry_at)
    SELECT DISTINCT lower(sha256), unixepoch() + 300 FROM archive_files
    WHERE archive_id = OLD.id AND length(sha256) = 64
    ON CONFLICT(sha256) DO UPDATE SET retry_at = excluded.retry_at;
END;

-- The password that opened an extracted archive (a library file), kept
-- whatever its source (the post text, the site, typed in) so it isn't lost
-- when the post or the site's copy of it changes. Also in post.json.
CREATE TABLE IF NOT EXISTS archive_passwords (
    archive_id INTEGER PRIMARY KEY,
    password   TEXT NOT NULL,
    found_at   INTEGER NOT NULL
);

-- The password (as the host wants it: Gofile takes its SHA-256) that
-- opened a passworded external link, by the host's content id, so
-- downloads from it can open it again.
CREATE TABLE IF NOT EXISTS link_passwords (
    link       TEXT PRIMARY KEY,
    password   TEXT NOT NULL,
    found_at   INTEGER NOT NULL
);

-- When a favorite or followed creator's post list was last read for
-- links (linkscan.rs).
CREATE TABLE IF NOT EXISTS link_scans (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    listed_at  INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

-- How many files each queued post has, to tell complete from partial.
CREATE TABLE IF NOT EXISTS library_posts (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    file_count INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id, post_id)
) WITHOUT ROWID;

-- Resolved post links ("this Patreon link is that post here"), per site.
-- ok = 0 records a failed lookup so it isn't repeated every time.
CREATE TABLE IF NOT EXISTS link_cache (
    site        TEXT NOT NULL,
    url         TEXT NOT NULL,
    ok          INTEGER NOT NULL,
    target_site TEXT,
    service     TEXT,
    creator_id  TEXT,
    post_id     TEXT,
    resolved_at INTEGER NOT NULL,
    PRIMARY KEY (site, url)
) WITHOUT ROWID;

-- Favorites/bookmarks read from the logged-in accounts on each site.
-- kind: 'creator' (post_id = '') or 'post'. data: the creator or post as JSON.
CREATE TABLE IF NOT EXISTS site_favorites (
    site       TEXT NOT NULL,
    kind       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    post_id    TEXT NOT NULL DEFAULT '',
    position   INTEGER NOT NULL DEFAULT 0,
    data       TEXT NOT NULL,
    fetched_at INTEGER NOT NULL,
    PRIMARY KEY (site, kind, service, creator_id, post_id)
) WITHOUT ROWID;

-- Files behind external links in posts (MEGA, Google Drive, catbox...), by link.
CREATE TABLE IF NOT EXISTS external_links (
    link       TEXT PRIMARY KEY,
    files      TEXT,
    error      TEXT,
    fetched_at INTEGER NOT NULL
);

-- Post references for explicit password failures, never candidate passwords.
-- The link's definitive result is in external_links, not duplicated here.
CREATE TABLE IF NOT EXISTS locked_link_posts (
    link       TEXT NOT NULL,
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    PRIMARY KEY (link, site, service, creator_id, post_id)
) WITHOUT ROWID;

-- Files the user downloaded in a Gofile link's own window (no Premium
-- token): the post's files for that link, and where the window saved each
-- until the download queue moves it into place.
CREATE TABLE IF NOT EXISTS gofile_browser_files (
    url      TEXT PRIMARY KEY,
    code     TEXT NOT NULL,
    file     TEXT NOT NULL,
    staged   TEXT,
    added_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS gofile_browser_files_code ON gofile_browser_files (code);

-- Per-creator choices.
CREATE TABLE IF NOT EXISTS creator_prefs (
    site              TEXT NOT NULL,
    service           TEXT NOT NULL,
    creator_id        TEXT NOT NULL,
    skip_preview_gifs INTEGER NOT NULL DEFAULT 0,
    skip_redgifs_copies INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

-- The same creator on another site, matched by the platform's own ID
-- (Patreon, OnlyFans, Fansly...). other_id NULL = not on that site (checked
-- again after a few days).
CREATE TABLE IF NOT EXISTS creator_links (
    site TEXT NOT NULL,
    service TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    other_site TEXT NOT NULL,
    other_id TEXT,
    checked_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id, other_site)
) WITHOUT ROWID;

-- Profile mappings may be resolved by either cached platform identity.
CREATE INDEX IF NOT EXISTS creator_links_profile_id ON creator_links (service, creator_id);
CREATE INDEX IF NOT EXISTS creator_links_profile_other ON creator_links (service, other_id);

-- The same post on another site (post IDs are the platform's own).
CREATE INDEX IF NOT EXISTS library_files_by_post_id ON library_files (post_id, service);
CREATE INDEX IF NOT EXISTS downloads_by_post_id ON downloads (post_id, service);
CREATE INDEX IF NOT EXISTS library_posts_by_post_id ON library_posts (post_id, service);

-- Legacy remembered passwords, retained for migration verification.
-- Do not write new credentials here.
CREATE TABLE IF NOT EXISTS saved_logins (
    kind      TEXT NOT NULL,
    target    TEXT NOT NULL,
    username  TEXT NOT NULL,
    password  TEXT NOT NULL,
    saved_at  INTEGER NOT NULL,
    failed_at INTEGER,
    error     TEXT,
    PRIMARY KEY (kind, target)
) WITHOUT ROWID;

-- Non-secret metadata for remembered credentials secured by the OS vault.
CREATE TABLE IF NOT EXISTS credential_logins (
    kind      TEXT NOT NULL,
    target    TEXT NOT NULL,
    username  TEXT NOT NULL,
    failed_at INTEGER,
    error     TEXT,
    PRIMARY KEY (kind, target)
) WITHOUT ROWID;

-- Multiple remembered mirror accounts; sessions still live one per site.
-- The old tables remain readable to migrate a previously saved login.
CREATE TABLE IF NOT EXISTS credential_site_accounts (
    site      TEXT NOT NULL,
    username  TEXT NOT NULL,
    failed_at INTEGER,
    error     TEXT,
    PRIMARY KEY (site, username)
) WITHOUT ROWID;

-- File-host account metadata and legacy sessions. New API keys are vault-only.
CREATE TABLE IF NOT EXISTS host_accounts (
    host         TEXT PRIMARY KEY,
    username     TEXT NOT NULL,
    session      TEXT NOT NULL,
    logged_in_at INTEGER NOT NULL
);

-- Files the user deleted by hand: never downloaded again, in any post or
-- bulk download. Matched by URL, or by SHA-256 for the same post on
-- another site.
CREATE TABLE IF NOT EXISTS deleted_files (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    url        TEXT NOT NULL,
    name       TEXT NOT NULL,
    sha256     TEXT,
    deleted_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id, post_id, url)
);
CREATE INDEX IF NOT EXISTS deleted_files_by_post ON deleted_files (post_id, service);

-- Per-creator file-name filter (a regular expression): matching files are
-- skipped by every download. Saved on each linked site of the creator.
CREATE TABLE IF NOT EXISTS creator_filters (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    pattern    TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

-- The site a creator's files should come from first when several sites
-- have a post (saved on each linked site of the creator).
CREATE TABLE IF NOT EXISTS creator_preferred_site (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    preferred  TEXT NOT NULL,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

-- Tag rules (see autotags.rs): the lines of a creator (saved on each linked
-- site), or the global lines (site, service and creator_id empty).
CREATE TABLE IF NOT EXISTS tag_lines (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    lines      TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

-- The tags the tag rules gave each post (AutoTags as JSON), with the
-- version of the lines that gave them.
CREATE TABLE IF NOT EXISTS post_auto_tags (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    version    TEXT NOT NULL,
    data       TEXT NOT NULL,
    PRIMARY KEY (site, service, creator_id, post_id)
) WITHOUT ROWID;

-- Hosts of external links in posts that can't be downloaded from (yet),
-- logged so they can be reported. Posts are kept by id only, up to a few
-- hundred per host.
CREATE TABLE IF NOT EXISTS link_hosts (
    host       TEXT PRIMARY KEY,
    first_seen INTEGER NOT NULL,
    last_seen  INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS link_host_posts (
    host       TEXT NOT NULL,
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    link       TEXT NOT NULL,
    seen_at    INTEGER NOT NULL,
    PRIMARY KEY (host, site, service, creator_id, post_id)
) WITHOUT ROWID;

-- Where a site-hosted file is in a post on each site, so the download queue
-- can get it from whichever site has capacity (load sharing). Files are
-- keyed by SHA-256 and by name ("name:<lowercase name>"): the sites keep
-- the creator's original files, so the same name in the same post is the
-- same file.
CREATE TABLE IF NOT EXISTS file_mirrors (
    file_key   TEXT NOT NULL,
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    url        TEXT NOT NULL,
    seen_at    INTEGER NOT NULL,
    PRIMARY KEY (file_key, site, service, post_id)
) WITHOUT ROWID;
-- Posts looked up on another site for mirrors.
CREATE TABLE IF NOT EXISTS mirror_checks (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    other_site TEXT NOT NULL,
    checked_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, post_id, other_site)
) WITHOUT ROWID;

-- Hydrus Network: what each Hydrus client knows about a file (by SHA-256).
-- state: present | trashed | deleted | absent. ext: Hydrus's extension
-- (".jpg"), which with the storage folder gives the file's path on disk.
CREATE TABLE IF NOT EXISTS hydrus_files (
    client_id  TEXT NOT NULL,
    sha256     TEXT NOT NULL,
    state      TEXT NOT NULL,
    ext        TEXT,
    checked_at INTEGER NOT NULL,
    PRIMARY KEY (client_id, sha256)
);

-- Hydrus Network: library files sent to a client (file and its tags, URLs
-- and notes). state: done | deleted (removed in Hydrus: left alone) |
-- skipped | retry. meta_version: the mapping it was sent with; older ones
-- are sent again when the mapping improves.
CREATE TABLE IF NOT EXISTS hydrus_sync (
    client_id       TEXT NOT NULL,
    library_id      INTEGER NOT NULL,
    state           TEXT NOT NULL,
    meta_version    INTEGER NOT NULL DEFAULT 0,
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER NOT NULL DEFAULT 0,
    error           TEXT,
    updated_at      INTEGER NOT NULL,
    PRIMARY KEY (client_id, library_id)
);

-- Library cards read the latest note across clients. Index notes only,
-- without duplicating the ordinary successful sync rows.
CREATE INDEX IF NOT EXISTS hydrus_sync_library_notes ON hydrus_sync (library_id, updated_at DESC)
WHERE error IS NOT NULL;

-- Hydrus Network: tags of the kinds that can be taken back (tag rules,
-- post tags) as last sent for a library file, {service key: [tag]}.
CREATE TABLE IF NOT EXISTS hydrus_sent_tags (
    client_id  TEXT NOT NULL,
    library_id INTEGER NOT NULL,
    tags       TEXT NOT NULL,
    PRIMARY KEY (client_id, library_id)
) WITHOUT ROWID;

-- Hydrus Network: which folder holds each storage prefix (`f3a` -> prefix
-- "3a"), so files can be read straight from disk without the API.
CREATE TABLE IF NOT EXISTS hydrus_folders (
    client_id TEXT NOT NULL,
    prefix    TEXT NOT NULL,
    dir       TEXT NOT NULL,
    PRIMARY KEY (client_id, prefix)
);

-- Hydrus Network: the clients a creator's files (post_id '') or one post's
-- files go to, over the site and global defaults. clients: a JSON array of
-- client ids, [] for none. A creator's pick is saved on each of its linked
-- sites; a post's pick matches the post on any site (post ids are the
-- platform's own).
-- A creator's own tag options for Hydrus (saved on each linked site):
-- the tag service per client ({client id: service key}) and extra tags
-- for all their files.
CREATE TABLE IF NOT EXISTS hydrus_creator_tags (
    site         TEXT NOT NULL,
    service      TEXT NOT NULL,
    creator_id   TEXT NOT NULL,
    tag_services TEXT NOT NULL DEFAULT '{}',
    extra_tags   TEXT NOT NULL DEFAULT '[]',
    -- Their `creator:` name in Hydrus, when not the site's.
    hydrus_name  TEXT,
    -- {client id: config id}: the creator's Hydrus config per client.
    presets      TEXT,
    updated_at   INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS hydrus_targets (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    post_id    TEXT NOT NULL DEFAULT '',
    clients    TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id, post_id)
) WITHOUT ROWID;

-- Versions of the same post (tiers, qualities): per creator, the markers
-- that tell them apart, best first ("" = no marker), as a JSON list. Only
-- the best version found is downloaded. Saved on each linked site.
CREATE TABLE IF NOT EXISTS version_rules (
    site         TEXT NOT NULL,
    service      TEXT NOT NULL,
    creator_id   TEXT NOT NULL,
    markers      TEXT NOT NULL,
    window_hours INTEGER NOT NULL DEFAULT 72,
    -- JSON list: marker i is the same tier as the one above (both kept).
    joined       TEXT,
    updated_at   INTEGER NOT NULL,
    -- 1: markers are looked for in the post's description too.
    in_text      INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

-- Rules suggested for creators without one. state: new | none (nothing
-- found) | dismissed | applied. Worked out again when the creator's stored
-- post count (posts_seen) changes; data is the suggestion as JSON.
CREATE TABLE IF NOT EXISTS version_suggestions (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    state      TEXT NOT NULL,
    markers    TEXT NOT NULL DEFAULT '',
    posts_seen INTEGER NOT NULL DEFAULT 0,
    data       TEXT,
    checked_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

-- "Hide preview GIFs" suggested for creators who post a GIF next to a
-- video. state: new | none | dismissed. Worked out again when the stored
-- post count (posts_seen) changes; examples is a JSON list of post titles.
CREATE TABLE IF NOT EXISTS gif_suggestions (
    site       TEXT NOT NULL,
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    state      TEXT NOT NULL,
    posts      INTEGER NOT NULL DEFAULT 0,
    gifs       INTEGER NOT NULL DEFAULT 0,
    examples   TEXT NOT NULL DEFAULT '[]',
    posts_seen INTEGER NOT NULL DEFAULT 0,
    checked_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;

-- A creator's other accounts (Patreon + SubscribeStar + Gumroad...), as the
-- Kemono-framework sites list them ("Linked accounts", made by their
-- community), both ways. Kept for good, also if the site goes away.
CREATE TABLE IF NOT EXISTS linked_accounts (
    service TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    other_service TEXT NOT NULL,
    other_id TEXT NOT NULL,
    other_name TEXT,
    source TEXT NOT NULL,
    PRIMARY KEY (service, creator_id, other_service, other_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS linked_accounts_reverse ON linked_accounts (other_service, other_id);
-- When a site's list of a creator's linked accounts was last read.
CREATE TABLE IF NOT EXISTS linked_accounts_checked (
    site TEXT NOT NULL,
    service TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    checked_at INTEGER NOT NULL,
    PRIMARY KEY (site, service, creator_id)
) WITHOUT ROWID;
-- Suggestions the user said no to ("{kind}:{key}").
CREATE TABLE IF NOT EXISTS dismissed_suggestions (
    key TEXT PRIMARY KEY
) WITHOUT ROWID;
-- Linked accounts joined into groups (every account reachable through
-- links): grp is the group's first "service:id". One creator listing each.
CREATE TABLE IF NOT EXISTS account_groups (
    service TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    grp TEXT NOT NULL,
    PRIMARY KEY (service, creator_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS account_groups_grp ON account_groups (grp);
-- Links the user removed (both ways): not stored again when a site lists them.
CREATE TABLE IF NOT EXISTS removed_links (
    service TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    other_service TEXT NOT NULL,
    other_id TEXT NOT NULL,
    removed_at INTEGER NOT NULL,
    PRIMARY KEY (service, creator_id, other_service, other_id)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS removed_links_reverse ON removed_links (other_service, other_id);

-- Broken posts reported to their site for re-import (one per post per site).
CREATE TABLE IF NOT EXISTS post_reports (
    site TEXT NOT NULL,
    service TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    post_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    error TEXT,
    created_at INTEGER NOT NULL,
    sent_at INTEGER,
    PRIMARY KEY (site, service, creator_id, post_id)
);

-- Posts a site has only previews (low-resolution copies) of. origin 'site':
-- the site says so (Pawchive: has_full false, with its preview_state);
-- 'same-files': another site's copy has the same files (by hash) as a post a
-- site said that of. hashes: the files' sha256 (JSON list). resolved_at: the
-- site has the full files now (or the copy's files changed).
CREATE TABLE IF NOT EXISTS preview_posts (
    site        TEXT NOT NULL,
    service     TEXT NOT NULL,
    creator_id  TEXT NOT NULL,
    post_id     TEXT NOT NULL,
    origin      TEXT NOT NULL,
    state       TEXT,
    same_as     TEXT,
    hashes      TEXT NOT NULL DEFAULT '[]',
    first_seen  INTEGER NOT NULL,
    checked_at  INTEGER NOT NULL,
    resolved_at INTEGER,
    download_pending INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (site, service, creator_id, post_id)
);
CREATE INDEX IF NOT EXISTS preview_posts_post ON preview_posts (service, post_id);

-- Boorus (issue 22). booru_checks: each file (by MD5) asked of each booru,
-- with the post found (NULL: nothing there); via 'api' or 'hydrus' (a URL
-- Hydrus had for the file). booru_posts: the posts found, tags in Hydrus
-- style (JSON list).
CREATE TABLE IF NOT EXISTS booru_checks (
    md5        TEXT NOT NULL,
    booru      TEXT NOT NULL,
    checked_at INTEGER NOT NULL,
    post_id    TEXT,
    via        TEXT NOT NULL DEFAULT 'api',
    PRIMARY KEY (md5, booru)
) WITHOUT ROWID;
-- When Hydrus was last asked for a library file's booru post links.
CREATE TABLE IF NOT EXISTS booru_hydrus_checks (
    sha256     TEXT PRIMARY KEY,
    checked_at INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS booru_posts (
    booru      TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    md5        TEXT,
    url        TEXT NOT NULL,
    tags       TEXT NOT NULL DEFAULT '[]',
    sources    TEXT NOT NULL DEFAULT '[]',
    file_url   TEXT,
    width      INTEGER,
    height     INTEGER,
    via_hydrus INTEGER NOT NULL DEFAULT 0,
    fetched_at INTEGER NOT NULL,
    -- The file's SHA-256 once a copy is downloaded or matched (MD5 is the
    -- booru's own); why the booru shows no file ("banned", "deleted",
    -- "level"); its thumbnail and smaller copy.
    sha256     TEXT,
    hidden     TEXT,
    preview_url TEXT,
    sample_url TEXT,
    PRIMARY KEY (booru, post_id)
);
CREATE INDEX IF NOT EXISTS booru_posts_md5 ON booru_posts (md5);
-- A creator on each booru: the search for their posts (their artist tag, or
-- set by hand), how it was found, and how many posts it finds.
CREATE TABLE IF NOT EXISTS booru_creators (
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    booru      TEXT NOT NULL,
    search     TEXT,
    source     TEXT NOT NULL,
    count      INTEGER,
    checked_at INTEGER NOT NULL,
    -- When every post of the search was last listed (booru_creator_posts).
    indexed_at INTEGER,
    PRIMARY KEY (service, creator_id, booru)
) WITHOUT ROWID;
-- Public creator profile mappings, separated from effective local queries.
-- Imported candidates belong to the exact platform account they name.
CREATE TABLE IF NOT EXISTS creator_profile_queries (
    service TEXT NOT NULL, creator_id TEXT NOT NULL, booru TEXT NOT NULL, query TEXT NOT NULL,
    PRIMARY KEY (service, creator_id, booru, query)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS creator_profile_query_blacklist (
    service TEXT NOT NULL, creator_id TEXT NOT NULL, booru TEXT NOT NULL, query TEXT NOT NULL,
    PRIMARY KEY (service, creator_id, booru, query)
) WITHOUT ROWID;
-- Explicit public social mappings; no inferred names, private history or URLs.
CREATE TABLE IF NOT EXISTS creator_profile_social_queries (
    service TEXT NOT NULL, creator_id TEXT NOT NULL, target TEXT NOT NULL, identifier TEXT NOT NULL,
    PRIMARY KEY (service, creator_id, target, identifier)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS creator_profile_social_blacklist (
    service TEXT NOT NULL, creator_id TEXT NOT NULL, target TEXT NOT NULL, identifier TEXT NOT NULL,
    PRIMARY KEY (service, creator_id, target, identifier)
) WITHOUT ROWID;
-- Explicit local preferences and reviewed shared preferences remain separate.
CREATE TABLE IF NOT EXISTS creator_profile_names (
    service TEXT NOT NULL, creator_id TEXT NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('user','shared')),
    mode TEXT NOT NULL CHECK (mode IN ('text','account')), value TEXT NOT NULL,
    PRIMARY KEY (service, creator_id, source)
) WITHOUT ROWID;
-- The background booru cache fill (booru_fill.rs): per booru and search
-- ('' for the whole gallery), where it got to ("id:<lowest id seen>" or
-- the booru's own cursor) and when it was last listed to the end.
CREATE TABLE IF NOT EXISTS booru_fill (
    booru      TEXT NOT NULL,
    search     TEXT NOT NULL,
    cursor     TEXT,
    done_at    INTEGER,
    pages      INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (booru, search)
) WITHOUT ROWID;
-- Local-only catch-up checkpoints; never shared as historical fill cursors.
CREATE TABLE IF NOT EXISTS booru_catchup (
    booru TEXT NOT NULL,
    search TEXT NOT NULL,
    head TEXT,
    run_head TEXT,
    cursor TEXT,
    pages INTEGER NOT NULL DEFAULT 0,
    unverified INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (booru, search)
) WITHOUT ROWID;

-- One explicit bounded audit per site, consumed by the idle crawler.
CREATE TABLE IF NOT EXISTS booru_gap_audit (
    booru TEXT PRIMARY KEY,
    low_id INTEGER NOT NULL,
    high_id INTEGER NOT NULL,
    cursor TEXT NOT NULL
) WITHOUT ROWID;
-- Explicit audits are drained newest first; a fetched page still belongs to
-- the exact job that supplied its cursor, even after a new job is queued.
CREATE TABLE IF NOT EXISTS booru_gap_audit_queue (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    booru TEXT NOT NULL,
    low_id INTEGER NOT NULL,
    high_id INTEGER NOT NULL,
    cursor TEXT NOT NULL,
    matched INTEGER,
    UNIQUE (booru, low_id, high_id)
);
CREATE TABLE IF NOT EXISTS booru_gap_audit_history (
    booru TEXT NOT NULL,
    low_id INTEGER NOT NULL,
    high_id INTEGER NOT NULL,
    checks INTEGER NOT NULL DEFAULT 0,
    empty_checks INTEGER NOT NULL DEFAULT 0,
    last_checked INTEGER NOT NULL,
    PRIMARY KEY(booru, low_id, high_id)
) WITHOUT ROWID;
-- Coverage for explicitly selected numeric or date windows on opaque-ID boards.
CREATE TABLE IF NOT EXISTS booru_scan_windows (
    booru TEXT NOT NULL,
    window TEXT NOT NULL,
    queued_at INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued',
    page INTEGER NOT NULL DEFAULT 1,
    listed INTEGER NOT NULL DEFAULT 0,
    floor INTEGER,
    cursor TEXT,
    problem TEXT,
    checks INTEGER NOT NULL DEFAULT 0,
    empty_checks INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(booru, window)
) WITHOUT ROWID;

-- The scan worker only considers already queued windows, newest first.
CREATE INDEX IF NOT EXISTS booru_scan_active ON booru_scan_windows(booru, queued_at DESC, length(window) DESC, window DESC)
WHERE state = 'queued';

-- A user review is not evidence that the scanner completed the window.
CREATE TABLE IF NOT EXISTS booru_scan_manual_reviews (
    booru TEXT NOT NULL,
    window TEXT NOT NULL,
    reviewed_at INTEGER NOT NULL,
    PRIMARY KEY(booru, window)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS booru_scan_posts (
    booru TEXT NOT NULL,
    window TEXT NOT NULL,
    source_id TEXT NOT NULL,
    md5 TEXT,
    created INTEGER,
    checked INTEGER NOT NULL DEFAULT 0,
    post_id TEXT,
    PRIMARY KEY(booru, window, source_id)
) WITHOUT ROWID;

-- The posts a creator's booru search finds (as listed so far).
-- Result and next attempt for an exact-byte background verification.
CREATE TABLE IF NOT EXISTS booru_hash_checks (
    md5     TEXT NOT NULL,
    booru   TEXT NOT NULL,
    post_id TEXT NOT NULL,
    next_at INTEGER NOT NULL,
    matched INTEGER NOT NULL,
    sha256  TEXT,
    PRIMARY KEY (md5, booru, post_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS booru_creator_posts (
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    booru      TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    seen_at    INTEGER NOT NULL,
    PRIMARY KEY (service, creator_id, booru, post_id)
) WITHOUT ROWID;
-- Creators whose booru posts are followed: new posts on any of their
-- boorus download on their own.
CREATE TABLE IF NOT EXISTS booru_follows (
    service      TEXT NOT NULL,
    creator_id   TEXT NOT NULL,
    site         TEXT NOT NULL,
    creator_name TEXT NOT NULL,
    followed_at  INTEGER NOT NULL,
    checked_at   INTEGER NOT NULL DEFAULT 0,
    -- Per booru, the newest post id when followed: newer posts download
    -- ({} when the existing posts were queued too).
    since        TEXT NOT NULL DEFAULT '{}',
    PRIMARY KEY (service, creator_id)
) WITHOUT ROWID;

-- A creator's own booru tags never to download (JSON list), on top of
-- the global ones in Settings.
CREATE TABLE IF NOT EXISTS booru_blocked_tags (
    service    TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    tags       TEXT NOT NULL,
    PRIMARY KEY (service, creator_id)
) WITHOUT ROWID;

-- Booru posts never to download (the creator's booru gallery's blacklist).
CREATE TABLE IF NOT EXISTS booru_blocked (
    booru      TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    blocked_at INTEGER NOT NULL,
    -- The file's MD5: the same file is blocked on every booru.
    md5        TEXT,
    PRIMARY KEY (booru, post_id)
) WITHOUT ROWID;

-- Files the user blocked ("Never download this file"): by hash, on every
-- post, creator and site. Where the post is known, deleted_files also holds
-- the file by URL (for when the hash isn't known before downloading).
CREATE TABLE IF NOT EXISTS blocked_files (
    sha256     TEXT PRIMARY KEY COLLATE NOCASE,
    name       TEXT NOT NULL DEFAULT '',
    site       TEXT,
    service    TEXT,
    creator_id TEXT,
    post_id    TEXT,
    url        TEXT,
    -- 'you' (blocked by hand), 'hydrus:<client name>' (deleted there),
    -- 'rule' (a skip line of the creator's file rules) or 'booru' (a
    -- blacklisted booru post). The md5 column is added in db.rs.
    source     TEXT NOT NULL DEFAULT 'you',
    added_at   INTEGER NOT NULL
);

-- Explicitly removed pending Booru jobs do not come back through auto-follows.
CREATE TABLE IF NOT EXISTS booru_follow_dismissed (
    queue_post_id TEXT PRIMARY KEY
) WITHOUT ROWID;

-- Posts the user blocked ("Never download this post"): by the platform's
-- post ID, so the same post is blocked on every mirror site.
CREATE TABLE IF NOT EXISTS blocked_posts (
    service    TEXT NOT NULL,
    post_id    TEXT NOT NULL,
    site       TEXT NOT NULL,
    creator_id TEXT NOT NULL,
    title      TEXT NOT NULL DEFAULT '',
    added_at   INTEGER NOT NULL,
    PRIMARY KEY (service, post_id)
);

-- Files deleted in StashDDL to move to Hydrus's trash too (setting), kept
-- until the client is online.
CREATE TABLE IF NOT EXISTS hydrus_to_trash (
    client_id TEXT NOT NULL,
    sha256    TEXT NOT NULL,
    added_at  INTEGER NOT NULL,
    PRIMARY KEY (client_id, sha256)
);

-- User-created shareable lists contain only stable creator identities.
CREATE TABLE IF NOT EXISTS creator_lists (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    name      TEXT NOT NULL,
    creators  TEXT NOT NULL,
    cover_png BLOB
);

# The Argonaut database storage strategy

Keep SQLite. The first priority is to store a long definition once when
other records can refer to it cheaply. The second is to keep disposable
work separate from records that users can't reconstruct.

## What other clients do

- [Hydrus's master tables](https://github.com/hydrusnetwork/hydrus/blob/master/hydrus/client/db/ClientDBMaster.py)
  store SHA-256 as bytes with an integer file ID. Extra hashes, URLs,
  namespaces, subtags and tags have separate definitions. Hydrus caches
  frequently read definitions in memory and resolves batches together.
- [Hydrus's tag mappings](https://github.com/hydrusnetwork/hydrus/blob/master/hydrus/client/db/ClientDBMappingsStorage.py)
  store tag/file ID pairs in `WITHOUT ROWID` tables and index the reverse
  direction. [Its client](https://github.com/hydrusnetwork/hydrus/blob/master/hydrus/client/db/ClientDB.py)
  separates definitions, mappings and caches into different SQLite files.
  The [PTR guide](https://hydrusnetwork.github.io/hydrus/PTR.html) is an
  example of storing only the definitions and relationships a repository
  actually provides, not each file or the rest of its metadata.
- [digiKam](https://docs.digikam.org/en/setup_application/database_settings.html)
  separates regenerable thumbnail, similarity and recognition data from
  its primary database. Its
  [maintenance tools](https://docs.digikam.org/en/maintenance_tools/maintenance_database.html)
  expose cleanup and compaction instead of treating a growing file as a
  reason to wipe and re-index the library.

## What to adopt here

1. **Store keys in the form used for lookups.** The mirror cache stores
   canonical SHA-256 keys as 32 bytes on a compact copy, not 64 hex
   characters. The downloader still accepts both representations.
   A filename key and a hash key stay distinct: a hash lookup must
   not silently accept a different file with the same name.
2. **Deduplicate only where there is reuse.** Mirror rows that share an
   identical long URL point to an integer ID. Singleton URLs stay
   inline, and the URL-to-ID index is discarded after compaction so
   it doesn't store a second copy of every long string. No URL is
   guessed or canonicalized (signed links stay byte-for-byte intact).
   Booru URLs use reversible templates; Booru tags keep their original
   order and duplicates while sharing tag definitions and counts.
3. **Keep canonical records separate from derived caches.** Keep download
   history, follows, tags, link associations and hash mismatches. Treat
   saved HTTP pages and thumbnails as rebuildable. Measure their size and
   write patterns before moving anything to another file. Hydrus's
   multi-file setup is not a reason to introduce cross-file backup and
   restore complexity in The Argonaut yet.
4. **Make compaction reversible.** Build and check a separate SQLite
   copy, never rewrite the live file on startup. A legacy copy restores
   ordinary URLs, hash text and tag text without re-querying sites.
   Compare compacted snapshots on both sides, and test row counts,
   indexed lookups, changed content and fallback behavior before
   considering a wider rollout.

## Fixture result

For 190,000 synthetic mirror rows (paired filename and SHA-256 keys
plus a minority of single-key records), the compacted SQLite snapshot
went from 40.15 MB to 26.96 MB. Ten thousand indexed lookups returned
identical links and went from 107 ms to 124 ms in the same local test.
Legacy expansion restored every original row, including timestamps.
These are fixture results, not a forecast for an existing installation.

## Next experiments

- Measure reuse of verified SHA-256s across the library, download queue
  and mirror index. Use a shared integer identity only if it saves more
  than its dictionary and indexes add; keep advertised Booru MD5s
  separate from verified hashes.
- Measure duplicated mirror post payloads and HTTP responses before
  replacing either with references. Preserve offline post text and
  creator/password parsing; never prune user records as if they were
  transient HTTP responses.
- Add more indexes only for measured query paths. SQLite's
  [WITHOUT ROWID guidance](https://sqlite.org/withoutrowid.html) is useful
  for small composite-key mappings, not a blanket change for wide rows.

### Mirror-post page layout

The v0.2.356 database-copy measurements showed that wide mirror-post
records can waste substantial space in overflow pages even after
VACUUM. The opt-in compact copy now rebuilds only the mirror `posts`
table as an ordinary SQLite table, retaining the same composite primary
key, columns, indexes and triggers. This permits more JSON bytes to stay
on each table page at the cost of a separate primary-key index. The
running database is not migrated. Already-converted copies skip this
step, and the newer layout uses the same columns for older readers.

On 160,000 synthetic mirror posts, the table plus indexes went from
566.5 MB to 395.3 MB (30.2% smaller). Warm batches of 12,000 exact post reads
and 800 creator listings improved from 121 to 66 ms and 112 to 41 ms
respectively. The service/post-ID lookup batch took 59 ms versus 45 ms
(about 1.2 microseconds more per lookup). This is a storage-layout fixture,
not a prediction for an existing library.

The same copy-only layout also applies to `http_cache`, with an explicit
non-null primary key to preserve the old constraint. Cache keys, bodies
and fetch times are copied unchanged, including both older raw and newer
compressed responses. A 90,000-response synthetic fixture went from
330.6 MB to 239.5 MB (27.6% smaller including the key index); a warm
12,000-key batch went from 114 ms to 61 ms.

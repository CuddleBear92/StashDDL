# Boorus

StashDDL looks downloaded images and videos up on boorus by their MD5 hash,
then keeps the booru posts' links and tags. This is issue 22.

## Based on gallery-dl 1.32.22

The booru support is StashDDL's own Rust code. It was written against
**gallery-dl 1.32.22** (checked 2026-12-10), which was the reference for the
API calls, auth, tag kinds and post-page reading. The version is also recorded
in `src-tauri/data/boorus.json` under `basedOn`. The gallery-dl files used:

| StashDDL family | gallery-dl extractor |
| --- | --- |
| `danbooru` | `gallery_dl/extractor/danbooru.py` |
| `gelbooru` | `gallery_dl/extractor/gelbooru.py`, `gelbooru_v02.py` |
| `e621` | `gallery_dl/extractor/e621.py` |
| `moebooru` | `gallery_dl/extractor/moebooru.py` |

When a booru breaks, compare these files between 1.32.22 and the newest
gallery-dl, then bring the change over and update `basedOn`.

## Where things are

* **`src-tauri/data/boorus.json`** holds everything that is data. That means
  the boorus themselves (key, name, host and other hosts, API host, pacing,
  whether an account is needed, account hints). Per API family it also holds
  the post URL, the post-URL pattern, how tag kinds map to Hydrus namespaces,
  and the ratings. It's built into the app, so a change ships with the next
  build.
* **`src-tauri/src/boorus.rs`** holds the code per API family:
  * `lookup_md5` asks the booru.
  * `parse_danbooru`, `parse_gelbooru`, `parse_e621` and `parse_moebooru`
    read the answers.
  * `html_tag_kinds` and `xml_tag_kinds` read tag kinds from post pages and
    tag APIs.
  * The rest handles pacing, the Hydrus check, storage and the background
    lookup.
* **`src/components/Boorus.tsx`** is the Settings group and the post page
  section. It takes the list of boorus from the backend, so a new booru shows
  up there without any change.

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

This asks the real boorus for known posts. Gelbooru and Rule34.xxx are left
out because they need an account. It prints each post's tags, so missing
namespaces show at a glance.

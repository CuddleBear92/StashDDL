# Shared booru cache

Packs of booru posts (MD5s, file links, tags) for StashDDL clients to add
instead of paging through every booru themselves (Settings → Boorus →
Shared booru cache). Made with "Export for sharing…" there, into this
folder; the file names stay the same, so a new export replaces the old one.

- `manifest.json`: what each pack holds, its size and SHA-256.
- `all.7z`: every booru (tags shared, smaller than the packs added up).
- `<booru>.7z`: one booru. Packs over a million posts are split in parts
  (`<name>-2.7z`, …) to stay under GitHub's 100 MB file limit.

Pushing here doesn't build a release (the workflows ignore this folder).
See docs/BOORUS.md.

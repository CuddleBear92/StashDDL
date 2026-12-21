# The Argonaut v0.2: Hydrus Network

The Argonaut can now send what it downloads to [Hydrus Network](https://hydrusnetwork.github.io/hydrus/),
with tags, notes, URLs and dates, and can leave the files to Hydrus once they're in.
(Tracking issue: [#1](https://github.com/CuddleBear92/StashDDL/issues/1).)

## Setting it up

1. In Hydrus, turn on the Client API: *services → manage services → client api*. Note its port
   (45869 by default).
2. In Hydrus, open *services → review services → client api → add → from api request*. Leave the
   window open.
3. In The Argonaut, open *Settings → Hydrus Network* and add a client: a name, the address
   (`http://127.0.0.1:45869` when Hydrus runs on the same computer), then *Request access*.
   Approve the request in Hydrus. The Argonaut asks only for the permissions it uses.
4. Turn on *Send downloaded files to the default client*. The status light in the lower left
   shows whether the client is online, busy, offline or needs access.

Files already in your The Argonaut library are sent too. While Hydrus is closed, files wait and go out
when it's back.

## What gets sent

- **Files**: imported straight from disk when Hydrus runs on this computer, uploaded otherwise.
  Files you deleted in Hydrus are left alone. With more than one local file domain, choose
  which ones files go into.
- **Tags** (to *my tags* or a local tag service you choose): `<service> id:`, `creator:`,
  `title:`, the post's tags, `filename:` and `page:`. Each kind of tag can have its own namespace
  and tag services (*Tag kinds*). Only objective kinds (creator id, title, page) can go to a
  public tag repository, and only after a confirmation.
- **URLs**: the mirror's post, the original post (patreon.com, fanbox.cc, …), the file URL, and a
  link that opens the post in The Argonaut.
- **Notes**: the post text (e.g. a `patreon post` note), and archive passwords.
- **Dates**: the earliest date known per web domain becomes Hydrus's modified time for that
  domain. That is the source site's publish date, the mirror's added date, and the upload date
  on Gofile, Pixeldrain, MEGA, MediaFire and OneDrive. Dates only ever move earlier.
- **Archives**: zip, 7z and rar files are extracted (with the post's or site's password), and the
  images and videos inside are sent with `archive:` / `archive path:` tags. An archive holding only
  images and videos is deleted once Hydrus has everything in it (can be turned off).

When a post changes later (new title, tags, text, an earlier version found), its files are
updated in Hydrus too.

## Choosing where files go

- A post's own choice (on its page), then its creator's (creator page or *My creators → Hydrus*),
  then the site's (Settings), then the default client. Each can be one client, several or none.
- On a creator's page, *Hydrus tags* adds extra tags to all their files, picks a tag service per
  client, and sets the creator's name in Hydrus.
- *Save siblings file…* writes a tag-siblings file that links each creator's ids and names to one
  `creator:` tag, for *tags → manage tag siblings*.

## Saving downloads and disk space

- **Checking first**: before downloading, The Argonaut asks Hydrus whether it has the file (by
  SHA-256, MD5 for Gofile, or URL). Files Hydrus has aren't downloaded again.
- **Find files it has** marks files of known posts that Hydrus already has as downloaded.
- **Send to Hydrus, then delete The Argonaut's copy** removes files from the download folder once
  every client they go to confirms it has them. A dry run shows what would go first. The library
  keeps its records, so these files still count as downloaded and play from Hydrus.
- **Reading from Hydrus's storage**: a file only in Hydrus plays from Hydrus's own file storage,
  even while Hydrus is closed. If the storage can't be reached, it plays through the API instead.
  Post tiles and the viewer say when a file is in Hydrus or only in Hydrus, and *Downloaded* can
  filter on it.

## Also in v0.2

- Posts without a publish date sort by the mirror's date instead of falling to the end.

## Known limits

- The Hydrus calls are tested against a stand-in for its Client API, not yet against every Hydrus
  version. Older Hydrus versions that can't set times or choose file domains still get everything
  else.
- If Hydrus refuses `stashddl://` links, an `http://127.0.0.1:47264/open/…` link is sent instead.
  The Argonaut answers it while it runs.
- Tags aren't synced back from Hydrus into The Argonaut.

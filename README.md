<p align="center">
  <img src="src/assets/argonaut-logo.webp" alt="" width="270">
</p>
<h1 align="center">The Argonaut</h1>
<p align="center">Formerly StashDDL.</p>

<p align="center">
  A desktop download manager and follow/sync tool for<br>
  <b>kemono.cr</b> · <b>coomer.st</b> · <b>cum.st</b> · <b>pawchive.pw</b>
</p>

<p align="center">
  <a href="https://github.com/The-Nautilus-Society/Argonaut/actions/workflows/build.yml"><img alt="Build" src="https://github.com/The-Nautilus-Society/Argonaut/actions/workflows/build.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/The-Nautilus-Society/Argonaut/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/The-Nautilus-Society/Argonaut/actions/workflows/ci.yml/badge.svg?branch=main"></a>
</p>

<p align="center">
  Windows · macOS · Linux · <a href="LICENSE">MIT License</a>
</p>

<p align="center">
  <a href="https://github.com/The-Nautilus-Society/Argonaut/releases/latest"><b>Download</b></a> ·
  <a href="https://the-nautilus-society.github.io/Argonaut/">Project website</a> ·
  <a href="#features">Features</a> ·
  <a href="#known-gaps">Known gaps</a> ·
  <a href="#releases-and-updates">Releases and updates</a>
</p>

---

Browse creators and posts in a fast native gallery, download a single post or a whole creator, and
follow creators so new posts download automatically. Files are sorted into per-creator folders under
a location you choose.

> Status: early but working (v0.1). See [Known gaps](#known-gaps).

## Screenshots

<p align="center">
  <a href="docs/screenshots/home.png"><img src="docs/screenshots/home.png" alt="The Argonaut Home showing library, network, downloads and background activity" width="900"></a>
</p>

<details>
<summary>See creator browsing, posts, downloads, your library, and settings</summary>

<table>
<tr>
<td align="center"><a href="docs/screenshots/all-sites-creators.png"><img src="docs/screenshots/all-sites-creators.png" alt="Merged creator gallery across mirror sites" width="440"></a><br>Browse creators</td>
<td align="center"><a href="docs/screenshots/creator-page.png"><img src="docs/screenshots/creator-page.png" alt="Creator profile and merged post gallery" width="440"></a><br>Creator page</td>
</tr>
<tr>
<td align="center"><a href="docs/screenshots/post-page.png"><img src="docs/screenshots/post-page.png" alt="Post page with its files and download controls" width="440"></a><br>Post page</td>
<td align="center"><a href="docs/screenshots/downloads.png"><img src="docs/screenshots/downloads.png" alt="Download queue, speed graph, and per-file progress" width="440"></a><br>Download queue</td>
</tr>
<tr>
<td align="center"><a href="docs/screenshots/downloaded.png"><img src="docs/screenshots/downloaded.png" alt="Downloaded library grid of files" width="440"></a><br>Your library</td>
<td align="center"><a href="docs/screenshots/my-creators.png"><img src="docs/screenshots/my-creators.png" alt="Followed creators table with linked accounts and progress" width="440"></a><br>Followed creators</td>
</tr>
<tr>
<td align="center"><a href="docs/screenshots/sites.png"><img src="docs/screenshots/sites.png" alt="Sites and services with per-site request limits" width="440"></a><br>Sites and request limits</td>
<td align="center"><a href="docs/screenshots/settings.png"><img src="docs/screenshots/settings.png" alt="Library settings with download location and folder patterns" width="440"></a><br>Library settings</td>
</tr>
</table>

</details>

<p align="center"><sub>The app UI is shown with a demo library and placeholder artwork. No real accounts or personal data are shown.</sub></p>

## Features

- **Native gallery**: creators, post feeds, post detail with an image/video viewer. It is built on the
  sites' JSON APIs, not by embedding the websites.
- **Instant creator search** for Kemono and Coomer. Their full creator lists (about 108k and 220k
  creators) are mirrored into SQLite with a trigram FTS index, so searches return in milliseconds.
  The mirror refreshes daily in the background.
- **Caching everywhere**:
  - Thumbnails, avatars and banners go through a `thumb://` protocol backed by a size-capped disk
    cache.
  - API responses are cached in SQLite and served stale when a site is unreachable.
  - Posts you have browsed are stored locally.
- **Downloads**:
  - A persistent queue with N parallel downloads per server (each site's file servers and each file
    host count on their own), so a slow server never holds up the others.
  - A file that gets less than 2 MB in 3 minutes gives its slot back: it tries the same file from the
    post's copy on another site, else waits and tries again later.
  - Files already in the download folder that The Argonaut doesn't know about (from an earlier version,
    another folder pattern or another site's copy of the post) are recognised by name when a post
    is queued, and recorded as downloaded instead of fetched again. *Check files on disk* in
    Settings does the same for every stored post.
  - An optional speed limit (MB/s or Mbit/s) shared by all downloads; running downloads follow a
    new limit as soon as it's saved.
  - Resume via HTTP Range, `.part` files, sha256 verification when the site provides a hash, and
    retries with backoff.
  - MEGA files are waited for, however long that takes: quota and busy answers, and connections
    MEGA drops when the quota runs out, never fail a file (it retries, up to an hour apart, and a
    used-up quota holds every MEGA download until it's back). Only a file MEGA says is removed or
    taken down fails, so another version or a RedGifs copy never stands in for one that's still
    online. MEGA files that failed earlier for a passing reason go back in the queue at startup.
  - Per-file pause, resume and remove, plus pause-all, and clearing finished, failed or all entries.
- **Files from** (per creator, *Rules ▾ → Files from*, for creators on several sites): the site whose
  copy of a file is shown and downloaded first in merged posts, when another site keeps smaller,
  recompressed copies. Otherwise the sites' order in Settings decides. Files of the same post with
  the same name on two sites count as one file. When both sites' copies are downloaded and differ,
  the larger one is kept: a copy in the other's place replaces it only when larger, and the smaller
  of two copies side by side is deleted (and not fetched again). A file another site already put in
  its place no longer counts as downloaded unless it's the same file, so downloading the post again
  swaps in the better copy.
- **Tag rules** (per creator under *Rules ▾ → Tag rules*, for everyone in Settings): lines that tag
  posts and files by a word (or `.*` regular expression) in the title, file names, description or the
  post's own tags, as ticked per line. A match in a file name tags that file; anywhere else, every
  file of the post. A post tag a line matches is replaced by the line's tag, so a creator's tags can
  be cleaned up. Write namespaces into the tag (`character:nami`). Only stored posts are read, and a
  post is tagged again only when the lines change. The tags show under the post, apart from its own,
  and go to Hydrus as the *Your tag rules* kind; renaming or removing one takes the old tag back off
  files on your own tag services (never a public tag repository).
- **File rules** (per creator, *Rules ▾ → File rules*): ranked lines that skip or keep files by a
  word in their name, like a blacklist and whitelist in one list; the first line that matches a file
  decides. A word matches whole words in any case (`alt` catches "Scene Alt.mp4", not
  "Alternative.mp4"); tick `.*` for a regular expression instead. Tick *twin* and a line only applies
  when the post also has the same file without that word: `black` skips
  "bellacomm_black_post.jpg" only next to "bellacomm_white_post.jpg" (or any name that differs by one
  word), so posts with just one version keep it. With *merge* (on by default), skipped files whose twins
  turned out to be one file (the same video on MEGA and Drive) are shown and counted as one file
  too, since nothing is downloaded to prove they're the same. Keep lines win over the built-in skips (preview
  GIFs, RedGifs copies, lower resolutions), which sit at the bottom of the same list.
  Rules apply to every download (post, Download all, automatic checks) and to the creator on every
  linked site, and saving them removes skipped files still waiting in the queue. While editing, a
  preview lists each post a line touches with all its files (skipped, kept, the other version it
  matched, what's on disk); 👁 highlights one line's posts and a click opens the post over the panel.
  *Delete N skipped files on disk* removes those (changing the rules later allows them again).
  Catbox gives files made-up names, so for catbox links the text of the post's link is matched too.
  A filter saved by an older version becomes one regular-expression skip line.
  - **Twins as versions**: a skipped twin is a backup. If its kept twin fails for good (and no other
    host still has that file, not even a link with the same text like RedGifs "(White)" next to MEGA
    "(White)"), the skipped one downloads in its place as a stand-in, under its own name, replaced if
    the original arrives later. The post page shows it on its own tile ("✓ local · stand-in"), never
    in the kept file's place; deleting it doesn't stop the kept file from downloading. A *Pair* line (instead of Skip or Keep) skips nothing and only marks the
    two files as versions of each other.
  - **Post page**: twins show as one tile with the kept file in front and a switch (`white | black ·
    skipped`) to the other version; *Versions together / Apart* above the files shows them as separate
    tiles instead. In the viewer, V (or the button in the bar) flips between the two; a video carries on from the same moment (on the tile too), so the versions swap in place. Once a version has been shown it stays loaded while the file is open, so flipping back and forth is instant (the other version isn't loaded until the first flip).
  - **Hydrus**: a twin gets a `version:<word>` tag, and twins already in Hydrus are set as alternates
    of each other (needs the key's *manage file relationships* permission).
- **Versions of a post** (per creator, *Rules ▾ → Lower versions*): for creators who post the same
  thing once per tier or quality ("Scene (HD)" and "Scene (SD)", "Pinup 2K", "Pinup 720p" and
  "Pinup IMAGE", "Comic MAX" and plain "Comic"). List the markers one per line and drag them into
  order, best first. Posts whose titles match apart from a marker, and were posted within the chosen
  window of each other, count as versions of one post, and only the best version is downloaded. A
  lower version is still downloaded when the better one turns out to have nothing to download or
  one of its files fails for good. Titles are compared word by word, ignoring case and brackets,
  and a title may have extra words ("Scene 4K 120FPS version out now" and "Scene WIP Preview" are
  versions of one post). Tick *same tier* on a line to keep both it and the line above (e.g.
  *4K 120FPS = 4K 60FPS › 1080p › WIP Preview* downloads both 4K versions). The window defaults to a
  week, for creators who post a preview days before the release. *Also look for the markers in the
  description* is for creators who write the tier in the post instead ("Tier 2 Release" as its first
  line): a title without a marker takes the first marker near the top of the description, and titles
  are compared as they are ("FN Remedy for G8F" is a version of "FN Remedy & Toxin for G8F"). Each
  post's full text is read once in the background, a few seconds apart (even with the link scan
  off); posts not read yet are left alone. A preview groups the creator's stored posts into versions before you save, and
  *Delete N lower-version files on disk* removes lower versions whose better version is on disk
  too. The rule applies on every linked site. In the preview, click a post to see it over the page
  (your unsaved rule stays as it is; Esc or Backspace closes it), middle-click to open it on its
  site, filter it by title, and use a line's 👁 to highlight the posts that line matches. The preview
  updates a second after you stop typing.
  - **Suggestions**: rules are suggested, never applied on their own. The Argonaut finds markers in a
    creator's titles and tries the rules you saved for other creators (so *HD › SD* set up once is
    offered for the next creator who does the same). This runs on the creator page when it opens,
    shown next to the stats with *Approve*, *Review…* and dismiss. It also runs for everyone in
    My Creator in the background every few hours: *My Creator → 💡 Suggestions → Filter rules* lists them to approve
    one by one or all at once, with *Check my creators now*. Only posts already stored are used, so
    nothing is fetched.
- **Copy and paste links**: *Copy link* on a post or creator page (or Ctrl+C with nothing selected)
  copies its link on the site. Ctrl+V anywhere outside a text box opens a pasted link: a post or
  creator on Kemono, Coomer, Pawchive or Cum.st, or a post or creator page on Patreon, Fanbox,
  Fantia, OnlyFans, Fansly, SubscribeStar, Boosty, Gumroad, Afdian, DLsite, Discord or CandFans,
  looked up on the active sites (the one you're on first).
- **Deleting files**: delete a downloaded file from the viewer (Delete button or the Delete
  key), the Downloads list (🗑) or a post's Archives list. It's removed from disk and remembered, so
  no post or bulk download fetches it again, also from the same post on another site (matched by
  SHA-256). The post shows it as **Deleted** and counts as complete without it; "Allow download
  again" on the post page undoes this. Backspace closes the viewer.
- **Deleting posts and creators**: *Delete downloaded files* on a post page, or right-click a post
  in a creator's posts or a posts gallery, removes that post's files, `post.json` and folder from
  disk. A creator's menu (right-click or ⋯) has *Delete all downloaded content…* for everything from
  that creator and *Delete skipped files on disk…* for files your current skip rules skip (lower
  resolutions, earlier versions, filters), with a count first. The posts themselves stay in the app
  with their stored details, for browsing and history. Deleted post files are remembered as deleted
  so syncs and *Download all* don't fetch them again; *Allow deleted files again* (post page or
  creator menu) undoes that. Deleting skipped files isn't remembered: they're skipped anyway.
- **Library**: every fully downloaded file is recorded in a library that's separate from the
  download queue, so clearing the queue or restarting never forgets what's on disk. Posts show
  **✓ saved** when every file is on disk, **◐ 2/5** when only some are, or **⏳ queued**. "Download
  all" skips complete posts and re-queues only the missing or failed files of partial ones;
  "Download post" does the same for one post. A file that's already in the post's folder is recorded
  instead of downloaded again.
  - **The library is the record**: posts, creator pages, stats and filters read what's saved from
    The Argonaut's database, not the download folder, so a NAS or network drive (SMB) is barely touched
    and a slow or busy drive never makes files look missing. The folder is only read when a file is
    opened or downloaded. Each library file keeps its size, SHA-256, MD5, width, height and
    duration (read from the file's header when it's downloaded, for PNG, JPEG, GIF, WebP, MP4/MOV
    and WebM/MKV; no ffmpeg needed).
  - **Check files on disk** (*Settings → Download location*): looks at every library file once, to
    notice files deleted or moved outside The Argonaut (they stop counting) or put back, and fills in
    sizes, dimensions and durations of older downloads. *Also work out missing hashes* reads those
    files in full. Nothing is marked missing while the download folder itself can't be reached.
- **Lower-quality fallback** (cum.st): if a video's original can't be downloaded, the best smaller
  version the site offers (e.g. 720p) is saved instead as `name [LQ 720p].mp4` and marked **LQ**
  everywhere. It counts as on disk but not complete, so downloading the post or creator again retries
  the original. Only when the original has fully downloaded is the LQ copy deleted.
- **File server fallback**: Kemono/Coomer downloads try each of their mirrored file servers. Pawchive
  files live on one server only, so on failure the post is looked up again in case the file moved
  or its signed link expired.
- **Local playback**: downloaded files play from disk in the built-in viewer, with seeking. This works
  from the post page (files on disk get a "✓ local" badge) and from the Downloads page (▶ button).
  Files not yet downloaded stream from the site. If the site's copy won't load (an error, or a video
  that never starts within 15 seconds, like cum.st files stored empty), the viewer looks for the same
  file (by SHA-256) in the same post on the creator's other enabled sites and plays it from there,
  marked "from Coomer" and so on. Failing that, it plays the site's lower-quality versions (cum.st's
  720p/240p streams), marked "lower quality". The viewer can also open a file in your default app or show it in
  its folder.
- **Downloaded page**: everything on disk, followed or not. A **Creators** view (the browse grid
  with banners, plus posts, files and size downloaded per creator, sortable by recent, size, files or
  name) and a **Posts** view (everything downloaded, newest first, with saved/partial/LQ badges).
  Both can be filtered by site and searched.
- **My Creator**: every followed creator plus everyone you've downloaded from without following,
  with a follow checkbox and sortable columns (follow state, name, posts, latest post, % downloaded,
  storage, last check, auto, on). Filter by All / Following / Not followed, or search. For each creator, the posts, images and videos, the latest
  post date, posts downloaded (with a ring for the % of posts fully downloaded, and an inner ring for
  bytes when the site gives file sizes), disk usage against the total size, and buttons or a
  right-click menu to download everything missing, check now, or refresh the post list.
- **Sites & services** (Settings): drag (or ▲▼) to set the order of sites in the sidebar, switch
  sites off (hidden and not checked), or hide individual services from search and feeds. Each site
  has **request limits**: files at once, seconds between files and seconds between API requests.
  Pawchive defaults to 1 file at a time, 1.5 s apart, because its admin has banned heavy scrapers;
  the others default to 3 files and 0.35 s between requests. **Check** tests each site's API, a thumbnail and a real file
  download, to show whether a site is usable right now.
- **Following**: follow a creator with or without its back catalogue. A scheduler checks each followed
  creator once a day by default (set in hours or days in Settings), pages back until it reaches posts
  it has already handled, and queues the new ones. Each creator keeps its own last-checked time, so
  restarting or updating the app doesn't check them all again.
- **Across sites**: the same creator is found on the other sites that have them, service by service
  (Patreon, Fanbox and SubscribeStar on Kemono and Pawchive; Patreon on cum.st; OnlyFans and Fansly on Coomer and
  cum.st). A creator page links to them ("Also on"), and *Site favorites* can follow one site's
  favorites (or cum.st bookmarks) on another, e.g. Coomer favorites on cum.st when Coomer's files are
  down. Kemono, Pawchive and Coomer share IDs; cum.st is matched by the OnlyFans number (Coomer's
  `public_id`), the Fansly ID, or the Patreon vanity name (Kemono uses the Patreon user ID, cum.st
  the campaign ID). Matches are stored; creators not found are looked up again after a few days. Everyone in My
  creators (followed or downloaded from) is matched in the background, a few each minute.
  A follow is of the creator, not of one site: following (or unfollowing, pausing, switching
  auto-download) on any site does it on every linked site, and copies linked later are followed
  too, starting from their next new post. A post already downloaded through one site is never
  fetched again through another, so each site only fills the gaps.
  Posts keep the platform's own post ID on every site, so the same post is linked too: a post
  downloaded from one site shows as downloaded on the others ("via Pawchive"), its files aren't
  downloaded a second time from another site (matched by SHA-256), and when a site's file servers
  are down a file is fetched from the same post on another site instead (checked against its
  SHA-256).
- **One creator page across sites**: a creator on several sites lists the posts of all of them
  together (the ⧉ All sites button in the row of site icons, the default): every post that's on any
  of them, each once (matched by the platform's post id), newest first, with the sites it's on as
  icons on the card. Settings' site order decides which copy's files load first, the others standing
  in when one won't load. *Downloaded* counts what's on disk through any of them, and *Download all*
  fills the gaps from each. A site's icon shows only that site's posts. Files downloaded through the
  same post on another site play from disk (on a single site's page marked "✓ local · via Pawchive").
- **One post page across sites**: a post of a creator on several sites shows as all of them have it
  (the same ⧉ All sites row of icons, after the creator's name at the top; it lists only the sites
  that have the post, and isn't there when just one does; a site's icon opens just that site's copy). Files with the same hash or the same link show once, from the
  first site in Settings' order. The title, text and tags come from the copy updated last. *Download*
  fetches the post from each site in that order, so each file comes once, from the first site that
  has it. From a merged creator page, Older/Newer move through the merged list. The other sites' copies come
  from what's stored where there is one (a copy read before, or a followed creator's post list), so a
  merged post opens without asking every site again.
- **Posts open from what's stored**: a post read once opens from its stored copy from then on, without
  asking the site. When a stored post is opened after *Settings → Cache → Check stored posts with their
  site every (days)* (7 by default; 0 = never on its own), the site is read again in the background, so
  an edit shows the next time it opens. *↻ Refresh* on the post page reads it again right away (from
  every site, in the merged view). Stored post data is kept up to the *Post data limit* (10 GB by
  default; a post is about 5 KB, so that's around two million posts). When the limit is reached, the
  posts read longest ago go first (checked at startup); downloaded posts are always kept.
- **Linked accounts** (the same creator on other platforms: Patreon, SubscribeStar, Fanbox, Gumroad…):
  Kemono, Coomer and Pawchive list them per creator (made by their community; cum.st has no such list).
  They're kept for good, even if a site goes away, and joined into groups (every account reachable
  through links).
  - **Creator page**: after the row of sites, a divider and the creator's platforms (the open one
    lit); each opens that account's page, itself merged across sites.
  - **All sites creators**: a creator with linked accounts is one entry, listing every platform.
  - **Following**: following a creator also follows their linked accounts, and unfollowing unfollows
    them (*Settings → Linked accounts*, on by default; off, each platform is followed on its own).
  - **Mapping**: followed creators' links are read first (about once a month each), then every creator
    of the Kemono and Coomer lists, most favorited first, one every few seconds (*Settings → Linked
    accounts*, with how far it is). An account already found through another's list isn't read again.
  - **Editing** (*⋯ → Linked accounts…* on a creator): every linked account, with where the link
    came from; *Remove* takes one out of the group and keeps it out when a site lists it again
    (*Taken out* lists them, to put back). *Add an account* finds one by name, a creator link
    (`…/patreon/user/123`) or `service:id`. A link a site stops listing is dropped on the next read;
    links added by hand stay.
  - **Sharing**: *Export…* saves every link found, the ones taken out and which creators were read to a
    zip; *Import…* adds one (links it took out are taken out here too, unless linked by hand here). The app ships with a mapping too (`src-tauri/data/linked_accounts.zip`,
    an export), added on first start and whenever a new version brings a new one.
- **My Creator → 💡 Suggestions** groups what's suggested into sections that fold away (remembered):
  *Filter rules* (lower versions, preview GIFs), *Linked accounts* (other accounts of followed
  creators, not followed yet) and *Possibly the same creator* (the same handle on another platform or
  under another ID: a guess to check). Each can be followed, opened or dismissed.
- **Sidebar**: the arrow on *All sites* folds the site list away (the open site stays shown).
- **Tags**: a creator page has a dropdown of that creator's tags (with post counts) that narrows
  the current search, and tags on a post page open the creator filtered by that tag. The Posts page
  has a tag filter with suggestions from the site's popular tags (Kemono, Coomer and cum.st;
  Pawchive's post feed can't be filtered by tag).
- **Settings → Accounts**: manage logins and API keys for enabled mirror sites, boorus and file hosts.
  Home only shows enabled sign-ins that aren’t green, without account details.
- **File host accounts** (Settings → Accounts → File hosts): log in to **MEGA** (email, password and the
  6-digit 2FA code if the account has one) and add a **Pixeldrain** API key, so links in posts
  download with your account's plan, transfer quota or credit instead of the anonymous limits. The
  page shows each account's plan and transfer use when the host provides it. Choose Remember password
  if you want supported accounts to sign in again automatically. Argonaut stores remembered
  sign-in passwords, account API keys and proxy credentials in Windows Credential Manager, macOS
  Keychain or the Linux desktop Secret Service. Moving a database to another computer does not
  transfer vault entries. New user-facing backups and exports omit legacy copies of those credentials,
  but can still contain active sessions and other private settings. Use **Settings → Accounts → Old database credentials** to remove verified old copies by site or in bulk. Existing backups are not changed. MEGA logins need a short proof of
  work (MEGA's "hashcash"),
  which the bundled copy of the `mega` crate in `src-tauri/vendor/mega` adds.
- **Site favorites** (My Creator → ★ Site favorites): favorite creators and posts from every site
  you're logged in to, in one list, re-read every few hours. Follow creators one at a time or all at
  once; once followed, a creator leaves the list. Favorite posts show their download state and can
  all be downloaded at once. Settings can auto-follow new favorite creators (optionally with their
  back catalogue) and auto-download new favorite posts.
- **Folder templates** (defaults):
  - Creator folder: `{service}/{creator}` (by platform, so a creator's posts from all four sites share one
    folder; installs that already downloaded with the old `{site}/{service}/{creator}` keep it)
  - Changing the pattern later offers to rearrange what's downloaded: files are moved and renamed
    (with post.json, link files and extracted archives), the library follows, identical files that
    land in the same place are kept once, and emptied folders are removed.
  - Post folder: `{date} {title} [{post_id}]`
  - File name: `{index} {filename}`

  A `post.json` with the title, text, tags, date and file list is written next to each post's files,
  which is handy for Stash scrapers. Each file in it says whether it's `saved` (and `savedAt`), and
  once downloaded, its `sha256`, `md5`, `size`, `width`, `height` and `durationMs` from the file
  itself where the site gave none (updated a few seconds after a post's files finish).
- **Gofile** is treated gently, as it blocks addresses (for the browser too) that use it too hard: one
  request at a time, two seconds apart, one guest account kept across restarts, downloads take their
  link from the listing, and when Gofile asks to slow down it's left alone for 15 minutes (doubling up
  to four hours while it keeps asking).
- **Reporting broken posts** (off by default, Settings → Downloads): a post is reported to its site
  for re-import when a file can't be had from the site's own server (404), when another site's copy
  of the post has files it lacks (seen when downloading a merged post), or when a download link in
  it is dead (removed, taken down, DMCA). Kemono, Coomer and Pawchive get the post flagged; cum.st
  gets a report whose text says what's wrong in plain words. Each post is reported once per site,
  20 seconds apart, and only while you're signed in there. The list of reports sits under the setting.
- **External file hosts**: files a post links to on MEGA (files and folders), Google Drive (files
  and folders), catbox, pixeldrain, Dropbox, RedGifs, Gofile, MediaFire, Bunkr, KrakenFiles, Workupload,
  files.fm, OneDrive (files and folders where the host has them) and Catbox Cloud (an artist's own
  `<name>.catbox.cloud` pages; each pack's files), webmshare, Pixhost (galleries and pictures), Pornhub
  (video pages only; other Pornhub links stay in the unsupported list) and Patreon's own file links
  (`*.patreonusercontent.com`, while their signed link hasn't expired; pictures shown in the post text
  are left out, as the sites keep them as the post's files) are added to the post's files and downloaded with it,
  with resume (MEGA files are decrypted while downloading). In-app Gofile listings require a Premium API token
  in Settings → Accounts; without one, open the original share link in your browser. Google Drive supports public blob
  files and public folder listings; permission prompts and quota blocks are not bypassed. A MEGA link posted without its key is
  joined up with the key written elsewhere in the post (when it's clear which key goes with which
  link), and passworded Gofile, Workupload, files.fm and Catbox Cloud links are opened with the post's passwords
  (the password that worked is remembered for the link's downloads). The same file linked on several hosts
  is downloaded once, from the most direct host: files of equal size and the same name (or a made-up one) are matched before download, so two different files that happen to share a size are both kept;
  a download whose first megabyte matches a file the post already has is stopped, and finished
  files are compared by SHA-256 (a copy is never kept twice). catbox and RedGifs replace file names with made-up ones, so such a file takes
  the real name from the same file on MEGA, Google Drive or another host when there is one. Pixeldrain, MediaFire and OneDrive
  give each file's SHA-256: such files are matched by it before download and the download is
  checked against it. Gofile gives an MD5, used the same way. For other hosts the SHA-256 is worked out after
  download and stored. Every downloaded file's MD5 is kept too (with its SHA-256) in the library; `post.json` keeps each file's
  own name, its host and its name on disk. MEGA files show MEGA's own preview picture before
  they're downloaded, and RedGifs videos their poster frame (they also stream in the viewer), and the Downloads page shows each file's source (site or file host) by its
  icon. Switch off in Settings.
- **One copy of each video**: when a post has the same video in several resolutions (`Scene (1080).mp4`
  and `Scene (4K).mp4`, `loop_720p` and `loop_2160p`, `[UHD]`, `1920x1080`...), only the highest is
  downloaded. The names must be the same apart from the resolution (an `Alt` scene is its own video),
  and videos whose lengths are known and differ are kept. Skipped files are dimmed on the post page,
  with the reason. Switch off in Settings.
- **Preview GIFs (per creator)**: some creators upload a small GIF preview next to every video. The
  *Skip preview GIFs* switch in a creator's file rules (Rules ▾ → File rules) leaves out GIFs uploaded to
  the site itself when the post also has a video. If that video fails to download for good, the
  GIFs are downloaded after all, as lower-quality stand-ins (replaced if the video comes through
  later).
  Creators who post a GIF next to a video in a few posts are suggested for it under *My Creator →
  💡 Suggestions → Filter rules*, with the number of GIFs it would skip and a few example posts.
- **RedGifs copies (per creator)**: some creators link each video on RedGifs as a lower-quality
  "watch" copy next to the real download (MEGA and so on). The *Skip RedGifs copies* switch in a
  creator's file rules leaves out a post's RedGifs videos when the post has a video anywhere else. If
  one of those other videos fails to download for good, the RedGifs copies are downloaded after
  all, as a backup. Posts with only RedGifs videos are downloaded as usual. Off by default.
- **Archive passwords and extraction**: passwords written in a post ("Password: …") are shown on the
  post page with a Copy button. Downloaded zip, 7z and rar archives (split `.partN.rar` sets too)
  can be extracted from the post page into a folder next to the archive; the post's passwords are
  tried automatically, and you're asked for one if none of them work. Extraction isn't automatic.
  The passwords are also saved in the post's `post.json`, so they aren't lost with the database.
- **Link files**: each post folder gets a `<post id>` link file and each creator folder a
  `<creator id>` one (`.url` on Windows, `.desktop` on Linux, `.webloc` on macOS). Double-click
  one to open that post or creator in The Argonaut. They use `stashddl://` links:
  `stashddl://post/<site>/<service>/<creator id>/<post id>` and
  `stashddl://creator/<site>/<service>/<creator id>`. The app registers the scheme each time it
  starts (installers do too), and a link opened while it runs goes to the open window. Posts
  downloaded before this get their link files once, at the next start. Switch off in Settings.
- **Changing the download folder**: Settings → Download location → *Change…*. If there are
  downloads, the app offers to move them to the new folder (running downloads pause meanwhile and
  carry on after) or to leave them where they are and only save new downloads to the new folder.
  Only The Argonaut's own folders are moved, so other things kept in the old folder stay put. A bar
  shows how full the folder's drive is (The Argonaut's downloads, other files, free space), and the
  Cache section shows the thumbnail cache against its limit.
- **Portable mode**: put a file named `portable` next to the app, or use Settings → Storage, and
  the database, settings and caches live in `Argonaut-data/` beside it. A relative download folder
  (the portable default is `Downloads`) is resolved from the app folder, so the whole thing can move
  between machines or drive letters. The Windows build also ships as a ready-made portable `.zip`.
  "Next to the app" means beside the `.exe` on Windows, the `.AppImage` on Linux, or the `.app` on
  macOS.
- **Blacklist**: right-click a creator (or use ⋯ on their page) to blacklist them. They disappear from
  creator search and post feeds, are unfollowed, and can't be followed again until removed on the
  Blacklist page.
- **Right-click menu** on creators: follow (new posts only, or everything), open in your web browser,
  open their download folder, blacklist.
- **DMs** (cum.st): creator pages have **Posts | DMs** tabs and the Posts feed has a DMs view. DMs
  download like posts, into folders named `DM - …`. "Download all" and followed-creator checks
  include them, and following with "new posts only" skips existing DMs too.
- **Links between posts**: links in a post to a source platform post (Patreon, Fanbox, Fantia,
  OnlyFans, Fansly, SubscribeStar, Boosty) or to one of our sites are resolved to the same post on
  the site you're browsing. They're marked **↪ in app** and open there; Ctrl/⌘- or middle-click opens
  the original in the browser. Resolution order: the cache (which includes cum.st's own resolved
  links), the same post id under the current creator, then Kemono/Coomer's lookup by post id.
  Results are cached, and misses are retried after a few days. Links in plain-text posts are
  clickable too.
- **Filters**: creator pages have a **Downloaded only** switch (every post with files on disk,
  complete, partial or LQ, from the local library) and a **Hide posts ▾** menu with a toggle for
  text-only posts and, with a versions rule, lower versions. The Posts feed has the text-only switch
  too (a post that only links to files on MEGA, Google Drive and the like isn't text-only). Both are
  remembered between sessions.
- **Navigation**: Backspace goes up from a post to the page it was opened from, and from a creator
  page to the creator list, each where you left it (scroll position, search and filters kept). The
  creator name on a post does the same when you came from that creator's page, and opens the
  creator page otherwise. The site tabs and sidebar links return to where you last were in that
  section, and lists stay loaded for a few hours. ← and → move between posts on a post page; with a
  filter on the creator page, they follow the filtered list. In the viewer, ←/→ run
  on into the newer/older post at either end and pass over skipped files (filtered, variants,
  deleted); a skipped file still opens when you click it. Esc closes it. *Full screen* (or F, or a video's
  own full-screen button or a double-click) puts the viewer full screen, and ←/→ keep moving between
  files and posts there; Esc leaves full screen first. Posts of one to three pictures or
  videos show them large instead of as small thumbnails, and downloaded posts get an
  **Open folder** button.
- **Self-updating**: see [Releases and updates](#releases-and-updates).
- **Site addresses are configurable**, because these sites move domains every so often.
- **Hydrus Network** (Settings → Hydrus Network, work in progress toward v0.2, see
  [issue 1](https://github.com/The-Nautilus-Society/Argonaut/issues/1)): connect one or more named Hydrus
  clients through their Client API. *Request access* asks Hydrus for a key with the permissions
  The Argonaut needs (open services → review services → client api → add → from api request in Hydrus
  first). Each client gets a status light in the lower left of the window (online, busy, offline,
  needs access), checked every 30 seconds. Hydrus connections never go through the proxy, and a
  self-signed https certificate is accepted.
  - **Sending**: with *Send downloaded files to the default client* on, every library file goes to
    the default client. Hydrus is asked first which files it has: new ones are imported (straight from disk when
    Hydrus runs on this computer, uploaded otherwise), files deleted in Hydrus are left alone, and
    files it had already still get the metadata. Tags (to *my tags* or a chosen local tag service):
    `<service> id:<creator id>`, `creator:`, `title:`, the post's tags, `filename:` and `page:`
    (only from the file name). URLs: the mirror post, the original post (patreon.com etc.), the file
    URL and a `stashddl://` link. If Hydrus refuses that scheme, an
    `http://127.0.0.1:47264/open/post/…` link goes instead: The Argonaut answers on that port (from
    then on, while it runs) and opens the post. The post text becomes a note such as
    `patreon post`. The queue is the library itself, so while Hydrus is closed files wait and go out
    once it is back. A lower-quality stand-in waits for its original; archives are below.
  - **Which client**: a post's own pick (on its page) comes first, then its creator's (on the
    creator page or My Creator → Hydrus, saved on every site the creator is linked on), then the
    site's default (Settings), then the default client. Each can be one client, several, or none. A
    file that goes to several clients goes to each of them, and clean-up waits for all of them.
    My Creator → Hydrus lists every creator with where its files go and, per client, how many are
    sent, waiting or not sent, with filters and a picker for several selected creators at once.
  - **Checking first**: before a download, Hydrus is asked whether it has the file (by SHA-256, or
    MD5 for Gofile). Files it has aren't downloaded; they count as downloaded and still get their
    metadata. Files deleted in Hydrus aren't downloaded again unless you allow it.
  - **Deletions** (Settings → Hydrus, each off by default): files you delete in The Argonaut can go to
    Hydrus's trash; files you trash or delete in Hydrus can be deleted in The Argonaut too, and/or
    blacklisted by hash. Hydrus's trash is checked every few minutes; files deleted for good are
    found by the daily re-check.
  - **Dates**: each file gets the earliest date The Argonaut knows per web domain as Hydrus's modified
    time for that domain: the source site's publish date (`patreon.com`, `fanbox.cc`, …, also from
    earlier versions of the post), the mirror's added date (`kemono.su`, …), over every post the
    file is in, and when a file host says it was uploaded (Gofile, Pixeldrain, MEGA, MediaFire,
    OneDrive; files downloaded from now on). A date is only set when it's older than what Hydrus has, so nothing moves forward.
  - **Staying in step**: when a post changes (title, tags, text, an earlier version found), its
    files get their tags, notes and dates again. File states are looked up again daily (or with
    *Re-check files*): a file deleted in Hydrus is left alone, one imported again gets its metadata.
    Files with no known hash (other hosts) are looked up by URL before downloading. A file only in
    Hydrus plays through its API when its storage folder can't be reached.
  - **Cleaning up**: *Send to Hydrus, then delete The Argonaut's copy* deletes a file from the download
    folder once every client it goes to confirms it has it (asked right before deleting) and the
    file on disk still hashes the same. Choosing it shows a dry run first (files, folders and space),
    and *Clean up now…* runs it on demand. The library keeps the record, so the file still counts as
    downloaded and plays from Hydrus; folders left with only link files and the post's `.json` go too.
  - **Tags**: each kind of tag (creator id, creator name, title, the post's tags, filename,
    page, archive, password, a creator's extra tags) can get its own namespace and its own tag
    services per client (Settings → Hydrus → Tag kinds). Only objective kinds (creator id, title,
    page) can go to a public tag repository, after a confirmation. On a creator's page, *Hydrus
    tags* adds extra tags to all their files and picks their tag service per client.
  - **Creator siblings**: *Save siblings file…* writes every My Creator row's `service id:` tags
    and the names it goes by as siblings of one `creator:` name (the site's, or the *Name in
    Hydrus* set on the creator's page), in the `kemono.party_siblings.txt` style, to import under
    tags → manage tag siblings.
  - **File domains**: each client lists Hydrus's local file domains (read from Hydrus) to choose
    which ones files go into; none ticked is Hydrus's default, "my files". Files Hydrus already
    has are added to them too.
  - **Configs**: besides its default settings, a client can have configs, each with its own file
    domains, tag service and tag kinds, used for files from the sites and services you tick (e.g.
    Cum.st, or onlyfans and fansly on any site). A file that fits several configs goes through all
    of them: into all their file domains, with its tags in all their tag services. A config with
    no sites or services ticked is only used by creators set to it. On a creator's page, *Hydrus
    tags ▾* sets the creator to a config (or the default one) instead of picking by site.
  - **Hydrus page**: *Show new files in a Hydrus page* (on the default config or any config) adds
    each file it sends to a page (tab) in Hydrus, the configured page unless you name it, for reviewing new
    files. A page with that name is used, or a file search page is made when there's none (or it
    was closed). It needs the access key's *manage pages* permission: *Request access* asks for it,
    or tick it on the key in Hydrus (review services → client api).
  - **Finding what Hydrus has**: *Find files it has* looks up files of known posts that aren't
    downloaded (by hash, else by URL), and counts the ones Hydrus has as downloaded.
  - **Archives**: zip, 7z and rar files are extracted (with the password from the post or the
    site), and the images and videos inside go to Hydrus with the post's tags, notes and URLs, plus
    `archive:<name>`, `archive path:<path inside>` for files in subfolders, and the password as a
    `password` note and `password hex:` tag. An archive of only images and videos is deleted once
    Hydrus has everything in it (the extracted files stay; can be turned off), and the same archive
    in another post isn't downloaded again. One with other files too (PSD, PDF, …) is kept, or also
    imported as it is (Settings). Archives that need a password nobody gave, are broken, or hold more
    archives are kept and noted on the post page; extracting one by hand sends it again.
  - **In the library**: post tiles and the viewer say when a file is in Hydrus or only in Hydrus,
    and the Downloaded list filters on *In Hydrus* / *Not in Hydrus*.
  - **Reading from Hydrus's storage**: The Argonaut keeps a map of which folder holds each `fXX`
    storage folder (learnt from Hydrus, or from storage folders you enter) and only ever checks the
    paths of files it knows. A file no longer in the download folder plays from Hydrus's copy, also
    while Hydrus is closed. Folders that moved are found again under the known roots; an unplugged
    drive is reported, not forgotten.
- **Network proxy** (Settings → Network proxy): *System* (the default) follows the computer's proxy
  settings or the `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY` variables; *None* always connects
  directly; *Manual* takes an HTTP, HTTPS, SOCKS5 or SOCKS5h proxy with optional username and
  password and a bypass list. It covers everything the app fetches: site APIs, downloads, file
  hosts, thumbnails and the updater. Remote pictures and videos the viewer streams are relayed
  through the app (on 127.0.0.1) so they use the proxy too. *Test connection* checks a site through
  the proxy before saving.

## Sites

| Site       | Backend          | Creator search            | Login                           | Favorites                     |
|------------|------------------|---------------------------|---------------------------------|-------------------------------|
| kemono.cr  | Kemono API       | local index (full mirror) | `/api/v1/authentication/login`  | `/api/v1/account/favorites`   |
| coomer.st  | Kemono API       | local index (full mirror) | `/api/v1/authentication/login`  | `/api/v1/account/favorites`   |
| cum.st     | OnlyHaven API    | live API search           | Better Auth `/api/auth/...`     | bookmark pages (experimental) |
| pawchive.pw| Kemono API clone | local index (full mirror) | `/account/login` form           | `/api/v1/account/favorites`   |

cum.st does **not** run the Kemono framework. It has its own public, read-only API
([OpenAPI spec](https://cum.st/swagger/openapi.yaml)) with a different data model. Both are mapped to
one internal model. See [docs/API-NOTES.md](docs/API-NOTES.md).

cum.st asks API users not to mass-scrape the catalogue or bulk-mirror media. The Argonaut downloads only
what you choose. cum.st publishes no creator list, so for the merged All sites list The Argonaut loads one
in the background from its "recently updated" pages: the first run reads the creators with content
(about 51k, 50 per page) at an uneven 3 to 9 seconds a page, taking a couple of hours, and picks up
where it stopped if the app closes. After that, about once an hour, it reads only the pages that are
new since the last run, usually one. Every site also goes through a rate gate (350 ms between API
calls by default, set per site), and the client backs off when a site says to slow down.

## Building

Requirements: Rust (stable), Node 20+, and the
[Tauri 2 system dependencies](https://v2.tauri.app/start/prerequisites/). On Linux these are
`libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libsoup-3.0-dev`, `librsvg2-dev` and
`libayatana-appindicator3-dev`.

```bash
npm install
```

```bash
npm run tauri dev
```

```bash
npm run tauri build
```

Installers end up in `src-tauri/target/release/bundle/`.

On Linux, video playback in the app uses GStreamer. Install `gstreamer1.0-plugins-good` and
`gstreamer1.0-libav` (or your distro's equivalents) for MP4/H.264.

### Releases and updates

While a release is being built on GitHub Actions, the sidebar shows it ("Building v0.2.N"), with
an estimate of the time left based on recent builds. Tick **Install as soon as it's ready** and the
app installs it the moment it's published. The app asks GitHub at most once a minute, re-using the
last answer's ETag so unchanged answers don't count against GitHub's 60-an-hour anonymous limit.
It's switched off along with *Check for new versions automatically*.

**What's new**: click the version at the bottom of the sidebar for each release's notes, newest
first, with the installed version marked and newer ones shown as not installed yet (right-click it
to check for updates, middle-click for the GitHub page).

*Install new versions as soon as they're ready* (Settings → Updates, also in that sidebar box)
makes the app update by itself, e.g. while you're away: when a new release is found it's
downloaded, new downloads are held back, the running ones are allowed to finish, and then it
installs and restarts. Held and interrupted downloads continue after the restart.

Every push to `main` publishes a numbered release, `v<major>.<minor>.<build>`, where major.minor
comes from `version` in `src-tauri/tauri.conf.json` and the build number counts up. Bump major.minor
there when you want a new series. Each release has:

- **Windows**: `-setup.exe` (NSIS), `.msi`, and `-portable.zip` (`TheArgonaut.exe` plus a `portable`
  marker).
- **macOS**: a universal `.dmg` (paused for now; macOS builds aren't made until they're switched
  back on in `.github/workflows/build.yml`).
- **Linux**: `.AppImage`, `.deb` and `.rpm`.
- `latest.json`, the manifest the in-app updater reads.

Pull requests are built as a check; nothing is published.

**In-app updates.** The app checks the newest release on startup (this can be turned off in
Settings → Updates) and shows **Install & restart** in the sidebar when there's a new version:

- The update downloads while your downloads keep running. Then the queue stops starting new files,
  the ones in progress finish, and the update installs and restarts. While it waits, the sidebar
  offers **Install now** (interrupted files resume after the restart) and **Cancel**.
- When the update installs while you're in another app (a game, say), it stays out of the way: the
  Windows installer runs without a window, and The Argonaut comes back hidden in the system tray
  instead of opening over what you're doing. Click the tray icon (or *Open The Argonaut* in its menu)
  to bring it up. The tray icon is always there, with *Quit* in its menu.
- Installed Windows builds, macOS and the AppImage update through Tauri's signed updater.
- The portable Windows build downloads the new signed `…-portable.exe`, checks its signature, swaps
  itself in place and restarts. Your `Argonaut-data` folder is untouched. Testing 0.2.554 is the
  transition release for the new Argonaut asset names. Older portable Testing clients that skip
  it must close the app and replace only `TheArgonaut.exe` from the new portable ZIP once.
  Stable retains its compatibility alias until its own transition release.
- `.deb` and `.rpm` installs link to the release page instead.

Every update is checked against the public key in `tauri.conf.json`. CI signs with the repository
secret **`TAURI_SIGNING_PRIVATE_KEY`** (and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` if the key has one).
Without that secret, releases still build and publish, but without `latest.json`, so apps aren't
offered them as updates.

The builds aren't code-signed. The first time you run one, macOS needs right-click → Open, and
Windows SmartScreen may warn about an unknown publisher.

This repository uses SHA-256 git object IDs, which `actions/checkout` doesn't support yet. The
workflows check out with plain `git` instead.

### Tests

```bash
cd src-tauri && cargo test
```

The tests that hit the real sites are ignored by default:

```bash
cd src-tauri && cargo test -- --ignored --nocapture
```

`e2e_cumst_download_and_follow` runs the whole pipeline (search, queue, download with checksum
verification, `post.json`, de-duplication, then follow with a baseline and a sync) against the live
cum.st API. `e2e_kemono_index_search` mirrors both Kemono creator lists and times the searches.

## Architecture

Adding a site, platform, Booru or download host? See the [provider icon checklist](docs/PROVIDER-ICONS.md).

```
src/                     React 19 + TypeScript UI (Vite, TanStack Query)
  lib/api.ts             typed wrappers for every Rust command
  pages/                 Browse, Feed, Creator, Post, Following, Downloads, Settings (including Accounts)
src-tauri/src/
  sites/kemono.rs        Kemono API adapter (kemono.cr, coomer.st)
  sites/onlyhaven.rs     cum.st adapter
  sites/mod.rs           shared model: Creator, Post, MediaFile, Page
  http.rs                reqwest client: per-site rate gate, retries, session cookies, JSON cache
  db.rs, schema.sql      SQLite (WAL, r2d2 pool); creators + FTS5, posts, subscriptions, downloads, cache
  core.rs                browsing, queueing, follow/sync and accounts logic
  download.rs            queue supervisor and workers (Range resume, sha256, retries)
  sync.rs                scheduler for followed creators
  thumbs.rs              thumb:// protocol with disk cache and pruning
  storage.rs             installed vs portable data locations, switching between them
  media.rs               localhost server (random port + secret token) for playing downloaded files
  paths.rs               folder/file templates with cross-platform sanitising
```

Data lives in the OS app-data directory (`stashddl.db`) and thumbnails in the app cache directory,
or both in `StashDDL-data/` next to the app in portable mode.
A log is kept in `logs/` beside the database, one file a day (`stashddl-YYYY-MM-DD.log`);
earlier days are zipped. Settings → **Log** shows today's, with errors and warnings marked,
and copies the whole file for a bug report.

## Known gaps

- **cum.st bookmarks** aren't in the public API. They're read from the site's own bookmark pages
  (`/account/bookmarks/*/__data.json`, SvelteKit's devalue format), which can change without notice.
  Bookmarked creators are confirmed to work with a real account.
- Kemono **Discord** "creators" use a separate channel API and aren't supported. DMs, fancards and
  announcements aren't downloaded either.
- In large backfills (more than 25 new posts), `post.json` holds the feed preview text, not the full
  post body. This keeps request counts low.
- When a site's file servers are down (Kemono's `n1`–`n4` servers have had long outages), downloads
  try every server for each file, then stay queued with a "Retrying automatically" note and back off
  up to 30 minutes between tries, for about a day. They pick up again on their own when the servers
  return, and failed ones can be retried from the Downloads page.

## Support

[![Support The Argonaut on Ko-fi](docs/images/ko-fi.svg)](https://ko-fi.com/cuddlebear92)

## License

[MIT](LICENSE) © 2026 CuddleBear92

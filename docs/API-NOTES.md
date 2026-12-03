# Site API notes

Collected while building the adapters (December 2026). The sites change; treat this as a snapshot.

## Kemono API: kemono.cr, coomer.st

- Every API request needs `Accept: text/css`. The site's own notice says DDoS-Guard otherwise blocks
  JSON for scripted clients. Responses are JSON despite the header.
- Base path: `{base}/api/v1`.

| Endpoint | Notes |
|---|---|
| `GET /creators` | The full list as one JSON array (~3.4 MB for Kemono). `{id, name, service, indexed, updated, favorited}`, timestamps as unix ints. |
| `GET /{service}/user/{id}/profile` | `{id, name, service, indexed, updated, public_id, post_count, dm_count, ...}`. Timestamps are ISO strings without a timezone (UTC). `public_id` is a URL slug, not a display name. |
| `GET /{service}/user/{id}/posts?o=N[&q=]` | A plain array of 50 posts. An offset past the end returns **400** `{"error":"Offset N is bigger than total count M."}`. |
| `GET /{service}/user/{id}/post/{post_id}` | `{post: {..., content (HTML), file, attachments, tags, next, prev}, attachments: [{server, name, path}], previews, videos}`. `prev` is the newer post. |
| `GET /posts?o=N[&q=]` | `{count, true_count, posts}` |
| `POST /authentication/login` | JSON `{username, password}`. Returns a `session` cookie. A bad login gives 400 `{"error":"Username or password is incorrect."}`. |
| `GET /account/favorites?type=artist\|post` | 401 without a session. |
| `POST`/`DELETE /favorites/creator/{service}/{id}` | Add or remove a favorite. |

- List posts include `file` and `attachments` (`{name, path}`), so downloading a creator needs no
  per-post requests.
- `path` is `/ab/cd/<sha256>.<ext>`, so the file hash can be read straight from the path.
- Files: `{base}/data{path}?f={name}` returns a 302 to `https://nN.{host}/data{path}`.
- Thumbnails: `https://img.{host}/thumbnail/data{path}` (images only).
- Avatar: `https://img.{host}/icons/{service}/{id}`. Banner: `.../banners/{service}/{id}`.

## OnlyHaven API: cum.st

- OpenAPI spec: `https://cum.st/swagger/openapi.yaml`. The API is public, read-only and needs no
  auth. Fields are camelCase and timestamps are unix seconds.
- The site asks clients not to mass-scrape or bulk-mirror.
- Page size `n` is at most 50; the offset parameter is `o`.

| Endpoint | Notes |
|---|---|
| `GET /api/v1/creators?q&service&sort&o&n` | `{total, creators: [CreatorRow]}`. `q` must be 3+ characters. |
| `GET /api/v1/{service}/user/{id}/profile` | Has no post count; `CreatorRow.postCount` does. |
| `GET /api/v1/{service}/user/{id}/posts?o&n&q&type&sort` | `{total, posts}` with full attachments unless `compact=1`. |
| `GET /api/v1/{service}/user/{id}/post/{postId}` | `caption`, `captionHtml`, attachments with `variants`, `prev`/`next` as `{id}`. |
| `GET /api/v1/posts?...` | Global feed. `approximate: true` means `total` isn't exact. |
| `GET /api/v1/{service}/user/{id}/dms?o&n&q` | `{total, dms}`: DM list with attachments but **no dates**. |
| `GET /api/v1/{service}/user/{id}/dm/{dmId}` | DM detail: `caption`, `captionHtml`, `added`/`published`, `prev`/`next`. DM ids are UUIDs. |
| `GET /api/v1/dms?...` | Global DM feed (`creatorId`, `creatorName`). |

Site pages: posts are at `/{service}/user/{id}/post/{postId}`, creators at `/creators/{service}/{id}`,
and DMs at `/creators/{service}/{id}/dm/{dmId}`. The app stores DMs as posts with a `dm-` prefix
on the id.

- Attachments: `{sha256, storageKey, kind, mimeType, width, height, durationMs, bytes,
  variants: [{name: "original.mp4", bytes}], previewThumbhash, originalFilename}`.
- Media: `https://cdn.{host}/media/{sha256}/{variant}` (supports Range).
- Thumbnail: `https://img.{host}/thumbnail/{sha256}/preview.webp`. This works for videos too.
- `previewThumbhash` and `avatarThumbhash` are base64 [ThumbHash](https://evanw.github.io/thumbhash/)
  values. The UI decodes them into placeholders.
- Login is Better Auth: `POST /api/auth/sign-in/username {username, password}` sets a session cookie.
  A bad login gives 401 `{"code":"INVALID_USERNAME_OR_PASSWORD"}`. `/{base}/__data.json` has the
  layout's `user` (null when the session isn't recognised).
- Bookmarks: `/api/v1/bookmarks?keys=1` returns keys only. Full data comes from the server-loaded
  SvelteKit pages `/account/bookmarks/{creators,posts,messages}/__data.json?page=N`, encoded with
  [devalue](https://github.com/Rich-Harris/devalue) (`src-tauri/src/devalue.rs`). A logged-out
  request returns `{"type":"redirect"}`. The creators page lists `creators`; the posts and messages
  pages share the feed component and list `items` (API-shaped post objects, 50 a page) with
  `total`, `hiddenCount`, `bookmarkedKeys`, `filters` and `defaults`.

## Pawchive: pawchive.pw (pawchive.st redirects here)

A Kemono-framework clone (patreon, fanbox; ~100k creators). Same `/api/v1` routes as Kemono, plus
some differences:

- Login is the HTML form `POST /account/login` (username, password, location). Success is a 302 away
  from `/account/login` that sets a `session` cookie; failure redirects back to the login page.
  Favorites then use the Kemono API (`/api/v1/account/favorites?type=artist|post`).

- No `Accept: text/css` requirement. `GET /api/v1/posts` returns a plain array, not
  `{count, posts}`.
- No Kemono-style login (`/api/v1/authentication/login` is 404).
- Avatars and banners are at `{base}/icons/...` and `{base}/banners/...`, not on `img.`.
- List posts have file `path`s without a `server`. The post detail gives each file's `server`
  (`n1`–`n4.pawchive.pw`) and the exact path, which has an extra storage prefix, e.g.
  `/212/39/<sha>.jpg`. Files exist only on that server, so there's no mirror fallback.
- `preview_only: true` files are just preview images (used as the card cover).
- `deferred: true` attachments have no stored copy. The detail gives `temp_url` (called
  `temp_download_url` before December 2026) plus `temp_expires`, e.g.
  `https://t1.pawchive.pw/f/<id>/<name>?e=<expiry>&s=<sig>`. The file itself is temporary on their
  side and may disappear later. The link expires and changes on every fetch, and
  doesn't support Range (`416`). The app re-fetches the detail when a link has expired, and restarts
  a file from scratch when the server can't resume.
- Thumbnails: `https://img.pawchive.pw/thumbnail/data/<ab>/<cd>/<sha>.<ext>`.

## Other Kemono-family sites (December 2026)

- **nekohouse.su**: often named as an alternative, but its domain no longer resolves.
- Most "Kemono alternative" lists are SEO pages pointing at paid creator platforms or forums, not
  archives with an API.

# Provider icons

The app bundles icons through Vite imports in [`src/lib/favicons.ts`](../src/lib/favicons.ts). Tauri packages the resulting frontend, so supported providers don't need a network request for their icons in Accounts, creator badges, or download source badges.

| Kind | Location | Filename |
| --- | --- | --- |
| Mirror sites | `src/assets/favicons/mirrors/` | Site ID, e.g. `pawchive.png` |
| Creator platforms | `src/assets/favicons/services/` | Service ID, e.g. `subscribestar.png` |
| External download hosts | `src/assets/favicons/hosts/` | Lowercase host label with spaces changed to hyphens, e.g. `google-drive.png` |
| Built-in Boorus | `src/assets/boorus/` | Booru key from `src-tauri/data/boorus.json`; `.png` or `.ico` |

When adding a provider, get the icon from its public website or official brand assets. A cached copy of the site's published favicon is fine if the original is temporarily unreachable; verify it matches the site's mark rather than using a generic placeholder. Prefer a small, transparent PNG (around 32 px, native size if smaller). Decode it locally before adding it; do not check in an HTML error page, active SVG, account data, or a download URL that needs a token. Add or update the source in the inventory below. Add an alias instead of duplicating the same asset when one provider has several labels. Test the relevant UI with network requests blocked.

Patreon files reuse the Patreon service asset, and Catbox Cloud reuses Catbox. Unknown services and user-added booru.org boards can still try their existing cached remote lookup and fall back to a letter. Built-in sites should not use that fallback just because a remote site is slow or offline.

## Added icon sources

| Bundled key | Source |
| --- | --- |
| `hosts/bunkr` | [cached site favicon](https://t1.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://bunkr.cr&size=32) |
| `hosts/catbox` | [published icon](https://catbox.moe/favicon.ico) |
| `hosts/dropbox` | [published icon](https://cfl.dropboxstatic.com/static/metaserver/static/images/favicon.ico) |
| `hosts/filen` | [published icon](https://drive.filen.io/favicon.ico) |
| `hosts/files.fm` | [published icon](https://files.fm/favicon.ico) |
| `hosts/gofile` | [published icon](https://gofile.io/favicon.ico) |
| `hosts/google-drive` | [published icon](https://ssl.gstatic.com/images/branding/productlogos/drive_2026/v2/ico/drive_2026_32dp.ico) |
| `hosts/krakenfiles` | [cached site favicon](https://t1.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://krakenfiles.com&size=32) |
| `hosts/mediafire` | [cached site favicon](https://t1.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://www.mediafire.com&size=32) |
| `hosts/mega` | [cached site favicon](https://t0.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://mega.nz&size=32) |
| `hosts/onedrive` | [published icon](https://onedrive.live.com/favicon.ico) |
| `hosts/pixeldrain` | [cached site favicon](https://t3.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://pixeldrain.com&size=32) |
| `hosts/pixhost` | [published icon](https://pixhost.to/favicon.ico) |
| `hosts/pornhub` | [cached site favicon](https://t0.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://www.pornhub.com&size=32) |
| `hosts/redgifs` | [cached site favicon](https://t2.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://www.redgifs.com&size=32) |
| `hosts/webmshare` | [cached site favicon](https://t3.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://webmshare.com&size=32) |
| `hosts/workupload` | [published icon](https://workupload.com/favicon.ico) |
| `mirrors/coomer` | [cached site favicon](https://t0.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://coomer.st&size=32) |
| `mirrors/cumst` | [cached site favicon](https://t2.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://cum.st&size=32) |
| `mirrors/kemono` | [cached site favicon](https://t3.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://kemono.cr&size=32) |
| `mirrors/pawchive` | [cached site favicon](https://t2.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://pawchive.pw&size=32) |
| `services/afdian` | [published icon](https://afdian.com/favicon.ico) |
| `services/boosty` | [published icon](https://boosty.to/favicon.ico) |
| `services/candfans` | [cached site favicon](https://t2.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://candfans.jp&size=32) |
| `services/discord` | [published icon](https://cdn.prod.website-files.com/6257adef93867e50d84d30e2/62fddf0fde45a8baedcc7ee5_847541504914fd33810e70a0ea73177e%20(2)-1.png) |
| `services/dlsite` | [cached site favicon](https://t3.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://www.dlsite.com&size=32) |
| `services/fanbox` | [published icon](https://www.fanbox.cc/favicon.ico) |
| `services/fansly` | [cached site favicon](https://t0.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://fansly.com&size=32) |
| `services/fantia` | [published icon](https://fantia.jp/favicon.ico) |
| `services/gumroad` | [published icon](https://gumroad.com/favicon.ico) |
| `services/onlyfans` | [cached site favicon](https://t3.gstatic.com/faviconV2?client=SOCIAL&type=FAVICON&fallback_opts=TYPE,SIZE,URL&url=http://onlyfans.com&size=32) |
| `services/patreon` | [published icon](https://c5.patreon.com/external/favicon/rebrand/favicon.ico?v=af5597c2ef) |
| `services/subscribestar` | [published icon](https://assets.subscribestar.com/assets/public/images/favicons/apple-icon-57x57-8ae105b0252e7c32ebae49ab28dd8fa7.png) |

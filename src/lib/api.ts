import type { DateFormat } from "./media";
// Typed wrappers around the Rust commands in src-tauri/src/commands.rs.
import { invoke } from "@tauri-apps/api/core";

export type SiteId = "kemono" | "coomer" | "cumst" | "pawchive";
/** "pdf" is the viewer's own (the app lists PDFs as "other"). */
export type MediaKind = "image" | "video" | "audio" | "archive" | "pdf" | "other";

export interface SiteInfo {
  id: SiteId;
  label: string;
  baseUrl: string;
  services: string[];
  hasCreatorIndex: boolean;
  supportsFavorites: boolean;
  supportsLogin: boolean;
  /** Site publishes creators' DMs with files (cum.st). */
  hasDms: boolean;
  /** Switched on in Settings. */
  enabled: boolean;
  hiddenServices: string[];
  defaultLimits: SiteLimits;
  /** The site-wide feed filters by tag and lists the site's tags (not Pawchive). */
  hasTagFeed: boolean;
  /** The site-wide post search honours the query (Pawchive's doesn't). */
  hasPostSearch: boolean;
}

export interface Creator {
  site: SiteId;
  service: string;
  id: string;
  name: string;
  displayName: string | null;
  avatarUrl: string | null;
  bannerUrl: string | null;
  avatarThumbhash: string | null;
  indexed: number;
  updated: number;
  favorited: number;
  postCount: number | null;
}

export interface BrowseFileIndex {
  files: MediaFile[];
  saved: { id: number; url: string; name: string; sha256: string | null; quality: string | null;
    originalUrl: string | null; extracted: boolean; sameSource: boolean }[];
}

export interface MediaFile {
  url: string;
  /** The source identified this attachment as a preview. */
  previewOnly?: boolean;
  name: string;
  kind: MediaKind;
  thumbUrl: string | null;
  thumbhash: string | null;
  sha256: string | null;
  size: number | null;
  width: number | null;
  height: number | null;
  durationMs: number | null;
  /** The file's MD5, when the host gives one. */
  md5?: string | null;
  /** When a file host says it was uploaded (unix seconds). */
  uploaded?: number | null;
  /** Lower-quality versions, best first (cum.st video variants). */
  alternates?: { url: string; label: string; size: number | null }[];
}

/** The site has only previews (low-resolution copies) of a post's files. */
export interface PreviewOnly {
  /** What the site says about getting the full files (e.g. "pending"). */
  state: string | null;
  /** This copy has the same files as that site's, which says they're previews. */
  sameAs?: SiteId | null;
  since: number;
}

/** A booru's key in src-tauri/data/boorus.json (e.g. "danbooru"). */
export type BooruKey = string;

export interface CreatorProfileAccount {
  service: string;
  id: string;
  name: string;
}

export interface CreatorProfileQuery {
  service: string;
  creatorId: string;
  booru: BooruKey;
  query: string;
}

export type SocialTarget = "social:x" | "social:bluesky" | "social:instagram" | "social:deviantart" | "social:pixiv";

export interface CreatorProfileSocial {
  service: string;
  creatorId: string;
  target: SocialTarget;
  identifier: string;
}

export interface CreatorProfile {
  service: string;
  creatorId: string;
  name: string;
  displayName?: { mode: "text" | "account"; value: string } | null;
  accounts: CreatorProfileAccount[];
  booruQueries: CreatorProfileQuery[];
  blockedAccounts: CreatorProfileAccount[];
  blockedQueries: CreatorProfileQuery[];
  socialQueries: CreatorProfileSocial[];
  blockedSocials: CreatorProfileSocial[];
}

export interface CreatorProfilePage {
  items: CreatorProfile[];
  total: number;
  hasMore: boolean;
}

export interface CreatorProfileCounts {
  links: number;
  blacklist: number;
  booruQueries: number;
  booruBlacklist: number;
  displayNames: number;
  socialQueries: number;
  socialBlacklist: number;
}

export interface CreatorProfileCacheStats {
  local: CreatorProfileCounts;
  published: { counts: CreatorProfileCounts; bytes: number; checkedAt: number; snapshotHash: string; version: number; sites: string[] } | null;
  matchesPublished: boolean;
  localBytes: number;
  missingSiteIds: string[];
}

export interface CreatorProfileUploadPreview extends CreatorProfileCounts {
  sha256: string;
  bytes: number;
  excludedEntries?: number;
}

export interface CreatorProfileUploadReceipt {
  status: "draft" | "open" | "closed";
  prUrl: string;
  detail?: string;
}


/** A booru The Argonaut knows (src-tauri/data/boorus.json). */
export interface BooruSite {
  key: BooruKey;
  label: string;
  family: "danbooru" | "gelbooru" | "e621" | "moebooru" | "shimmie" | "rule34us" | "rule34xyz" | "sankaku" | "gelbooru01";
  host: string;
  otherHosts: string[];
  api: string | null;
  paceMs: number;
  /** The API doesn't answer without an account. */
  needsAccount: boolean;
  /** No account fields (the API takes none). */
  noAccount: boolean;
  /** Tiny thumbnails: cards can show its samples instead (setting). */
  smallThumbs?: boolean;
  userLabel: string | null;
  keyHelp: string | null;
  /** "booru.org" for its boards (added in Settings). */
  group?: string;
}

/** A booru.org board in the bundled directory: name, title ("" when the
 * same), images, NSFW (1). */
export type BooruOrgBoard = [string, string, number, number];

export interface BooruAccount {
  enabled: boolean;
  /** Danbooru/e621/Moebooru: the user name; Gelbooru/rule34.xxx: the user id. */
  user: string;
  apiKey: string;
  /** Cards show the booru's samples instead of its tiny thumbnails. */
  largeThumbs?: boolean;
  /** Left out of the MD5 lookups of downloaded files (searches only). */
  skipLookup?: boolean;
  /** Tags blacklisted on this booru only. */
  blockedTags?: string[];
}

export interface BooruSettings {
  /** Look up downloaded files on the boorus that are on, in the background. */
  lookup: boolean;
  /** Add the booru posts' links and tags to the files in Hydrus. */
  sendToHydrus: boolean;
  sites: Partial<Record<BooruKey, BooruAccount>>;
  /** Booru posts with any of these tags are never downloaded (each creator can add their own). */
  blockedTags: string[];
  /** The boorus' order in the app (keys; the rest follow). */
  order?: string[];
  /** booru.org boards added (names); each is the booru "borg-{name}". */
  booruOrg?: string[];
  /** Slowly page through the boorus while idle to cache posts, MD5s and tags. */
  cacheFill?: boolean;
  /** Null/absent includes all enabled sites. An explicit list can be empty. */
  cacheFillSites?: string[] | null;
  /** Find an exact copy of a saved hash mismatch when the booru is idle. */
  verifyMismatches?: boolean;
}

export interface BooruPackFile {
  file: string;
  bytes: number;
  sha256: string;
  posts: number;
}

export interface BooruMediaCounts {
  images: number;
  videos: number;
  gifs: number;
  unknown: number;
}

export interface BooruPackInfo {
  booru: string | null;
  label: string;
  posts: number;
  tags: number;
  files: BooruPackFile[];
  mediaCounts?: BooruMediaCounts | null;
  hashCounts?: BooruHashCounts | null;
}

export interface BooruHashCounts {
  uniqueFiles: number;
  postsWithoutMd5: number;
}

export interface BooruCacheCounts {
  posts: number;
  hashes: BooruHashCounts;
}

export interface BooruCacheSnapshot {
  countedAt: number;
  live: boolean;
  total: BooruCacheCounts;
  sites: Record<string, BooruCacheCounts>;
}

export interface BooruManifest {
  format: string;
  version: number;
  exported: number;
  packs: BooruPackInfo[];
}

export interface BooruShareStatus {
  manifest: BooruManifest | null;
  installed: string[];
  lastExport: number | null;
  lastExportBooru: string | null;
  publishedNotInExport: number;
  exportNotPublished: number;
  followed: string[];
  localSites: string[];
  error: string | null;
}

export type BooruArchiveCleanup = { files: string[]; bytes: number; skipped: number };

export type PeerBooruImport = {
  added: number;
  imported: number;
  skipped: number;
  failures: { file: string; error: string }[];
};

export interface ContributionGrowthBaseline {
  at: number;
  total: BooruCacheCounts | null;
  site: BooruCacheCounts | null;
}

export interface ContributionQueueStatus {
  sites: string[];
  batchSites?: string[] | null;
  automatic: boolean;
  remaining: string[];
  paused: boolean;
  phase: string;
  error: string | null;
  results: Record<string, { checkedAt: number; posts: number; message: string; url: string | null; failed: boolean }>;
  pending: { site: string; startedAt: number; url: string | null } | null;
  awaiting: Record<string, { site: string; startedAt: number; url: string | null }>;
  growthBaselines?: Record<string, ContributionGrowthBaseline>;
}

export interface BooruShareProgress {
  booru: string | null;
  phase: "downloading" | "importing" | "local" | "clearing";
  done: number;
  total: number;
  file: string;
}

export interface FillStatus {
  on: boolean;
  done: number;
  searches: number;
  pages: number;
  catchupUnverified?: string[];
  auditSites?: string[];
  gapSites?: string[];
  audits?: { booru: string; lowId: number; highId: number; nextBelow: number }[];
}

export interface BooruGapQueueRange {
  lowId: number;
  highId: number;
}

export interface BooruGapQueueBatch {
  added: number;
  alreadyQueued: number;
  invalid: number;
  queueFull: number;
}

export interface BooruCachedGapRanges {
  ranges: { startId: string; endId: string; checks: number; emptyChecks: number; lastChecked: number | null }[];
  nextAfterId: string | null;
  missingCount: string;
  coverage: { startId: string; endId: string; cachedCount: string; missingCount: string }[];
}

/** A Danbooru account's level and what it allows. */
export interface BooruAccountInfo {
  name: string;
  level: number;
  levelName: string;
  /** Tags one search may hold; null: no limit. */
  tagLimit: number | null;
  timeoutMs: number | null;
}

export interface BooruPost {
  booru: BooruKey;
  id: string;
  url: string;
  md5: string | null;
  tags: string[];
  sources: string[];
  fileUrl: string | null;
  width: number | null;
  height: number | null;
  /** Found among the URLs Hydrus has for the file (no tags read). */
  viaHydrus: boolean;
  /** Search results: a thumbnail and a smaller copy. */
  previewUrl?: string | null;
  sampleUrl?: string | null;
  /** Why there's no file (Danbooru): taken down (the artist's request or
   * DMCA), deleted, or above the account's level (e.g. a censored tag). */
  hidden?: "banned" | "deleted" | "pending" | "level";
  /** The API left the file out but the post's page shows a smaller copy (deleted or pending): its thumbnail. */
  pageFile?: boolean;
  /** The list left the file out; it's fetched when wanted (Idol Complex): its type, e.g. "video/mp4". */
  fileType?: string | null;
}

/** A creator on a booru: the search for their posts and how many it finds. */
export interface CreatorBooru {
  booru: BooruKey;
  search: string | null;
  /** user: set by hand; files: the artist tag of their files found there;
   * other: that tag, found on another booru; name: their name is an artist
   * there; shared: a shared creator profile; none: not found;
   * unchecked: not asked yet. */
  source: "user" | "files" | "other" | "name" | "shared" | "none" | "unchecked";
  count: number | null;
  /** The booru's search page. */
  url: string | null;
  checkedAt: number;
  /** How much of the search is downloaded (when there is one). */
  progress?: BooruProgress;
}

/** A creator's posts on a booru: downloaded of downloadable. */
export interface BooruProgress {
  /** Listed posts whose file is on disk (by MD5 or SHA-256). */
  have: number;
  /** Listed posts that can be downloaded (not taken down, deleted, above
   * the account's level, or blacklisted). */
  downloadable: number;
  /** Every post of the search has been listed (else `count` is the better
   * total). */
  indexed: boolean;
}

/** A downloaded post of one of the sites with the same file. */
export interface SitePostRef {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  title: string | null;
}

/** A booru download, as the Downloaded page shows it. */
export interface BooruCard {
  booru: BooruKey;
  postId: string;
  /** The post's page on the booru. */
  url: string;
  libraryId: number | null;
  name: string | null;
  sitePost?: SitePostRef;
}

/** The Booru follow button's numbers. */
export interface BooruFollowInfo {
  followed: boolean;
  followedAt: number | null;
  checkedAt: number | null;
  /** Boorus with a search for the creator. */
  boorus: number;
  /** Downloaded and downloadable posts across them (not taken down). */
  have: number;
  downloadable: number;
  /** Every listing has been gone through (the numbers are exact). */
  indexed: boolean;
}

/** A post in a booru's search, and whether its file is downloaded. */
export interface BooruListed extends BooruPost {
  downloaded: boolean;
  /** The downloaded file in the library (shown from disk). */
  libraryId: number | null;
  /** Its file is in the download queue. */
  queued: boolean;
  /** On the blacklist (this file, by MD5, on any booru): never downloaded. */
  blocked: boolean;
  /** The blacklisted tag the file has (on any booru), if any: never downloaded. */
  tagBlocked?: string | null;
  /** A site's post has the same file. */
  sitePost?: SitePostRef;
  /** Merged listing: the other boorus' posts with the same file (by MD5). */
  also?: BooruRef[];
}

/** A booru post, by where it is. */
export interface BooruRef {
  booru: BooruKey;
  id: string;
  url: string;
}

/** What queueing booru posts did. */
export interface BooruQueued {
  queued: number;
  /** Already downloaded or queued. */
  had: number;
  blocked: number;
  /** Skipped for a blacklisted tag. */
  tagBlocked: number;
  /** No original file to get (hidden without an account, or removed). */
  noFile: number;
}

export interface BooruPage {
  items: BooruListed[];
  /** Where the next page starts (null: the last page). */
  next: string | null;
}

export interface FileBoorus {
  libraryId: number;
  url: string;
  md5: string | null;
  posts: BooruPost[];
  notFound: BooruKey[];
}

export interface BooruStats {
  checked: number;
  found: number;
  /** Per booru: [asked, found]. */
  perBooru: Partial<Record<BooruKey, [number, number]>>;
  waiting: number;
  resting: BooruKey[];
}

export interface PreviewPost {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  title: string | null;
  creatorName: string | null;
  origin: "site" | "same-files";
  state: string | null;
  sameAs: SiteId | null;
  files: number;
  firstSeen: number;
  checkedAt: number;
  resolvedAt: number | null;
}

export interface Post {
  site: SiteId;
  service: string;
  creatorId: string;
  creatorName: string | null;
  id: string;
  title: string;
  text: string;
  html: string | null;
  published: number;
  added: number;
  edited?: number;
  files: MediaFile[];
  tags: string[];
  isDetail: boolean;
  /** Only previews of the files (see PreviewOnly). */
  preview?: PreviewOnly | null;
  prevId: string | null;
  nextId: string | null;
  /** Card image when no file has a thumbnail. */
  coverUrl: string | null;
  /** Files the listing couldn't represent (still media, not text). */
  unlistedFiles: number;
  /** Archive passwords found in the post text. */
  passwords?: string[];
  /** Files that won't be downloaded, each with the reason (a lower resolution of the same video, a preview GIF). */
  skipped?: SkippedFile[];
  /** Versions of the same file the creator's file rules paired. */
  versions?: TwinPair[];
  /** A link the creator attached to the post, with the site's preview of it. */
  embed?: PostEmbed | null;
  /** Earlier versions, each with only what the current version lacks. */
  revisions?: Revision[];
  /** The tags your tag rules give the post and its files. */
  autoTags?: AutoTags;
}

/** A tag rule line: a word (or expression) and where to look for it. */
export interface TagLine {
  text: string;
  regex: boolean;
  title: boolean;
  filename: boolean;
  description: boolean;
  /** The post's own tags (a matched one is replaced by this line's tag). */
  tags: boolean;
  /** The tag it gives, e.g. character:nami. */
  tag: string;
}

export interface AutoTags {
  /** Tags for every file of the post. */
  post: string[];
  /** Tags for one file only, by the file's link. */
  files: Record<string, string[]>;
  /** The post's own tags that lines replaced. */
  replaced: string[];
}

export interface TagPreviewPost {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  postTitle: string;
  published: number;
  tags: AutoTags;
  fileNames: Record<string, string>;
}

/** Archive header counts and declared size, without extraction. */
export interface ArchiveSummary {
  files: number;
  folders: number;
  unpackedBytes: number;
}

/** What The Argonaut keeps about one of a post's files (File details). */
export interface FileDetails {
  url: string;
  library: {
    id: number;
    dest: string;
    name: string;
    sha256: string | null;
    md5: string | null;
    size: number | null;
    completedAt: number;
    uploaded: number | null;
    quality: string | null;
    originalUrl: string | null;
    extractedTo: string | null;
    revision: string | null;
    missingAt: number | null;
    width: number | null;
    height: number | null;
    durationMs: number | null;
    checkedAt: number | null;
    downloadShaVerifiedAt: number | null;
    downloadMd5VerifiedAt: number | null;
  } | null;
  download: {
    id: number;
    status: string;
    error: string | null;
    attempts: number;
    totalBytes: number | null;
    doneBytes: number;
    createdAt: number;
    updatedAt: number;
    nextAttemptAt: number;
  } | null;
  disk: { path: string; exists: boolean; size: number | null; modified: number | null; created: number | null } | null;
  /** Hydrus clients that have it. */
  hydrus: string[];
}

/** Today's log file (or its last 2 MB). */
export interface LogText {
  path: string;
  folder: string;
  text: string;
  /** Bytes left off the start. */
  cut: number;
  size: number;
}

/** One release's notes (the changelog). */
export interface NetworkPrefs {
  paused: boolean;
  allowLocalHydrus: boolean;
}

export interface Release {
  version: string;
  /** Unix seconds. */
  published: number;
  notes: string;
  /** A testing build (listed on the testing channel only). */
  prerelease: boolean;
  installable: boolean;
}

/** A database backup (Settings → Updates). */
export interface DbBackup {
  name: string;
  /** The app version the database was from. */
  version: string;
  /** Unix seconds. */
  created: number;
  size: number;
  optimized: boolean | null;
  mode?: "raw" | "sanitized" | null;
}

/** A broken post reported to its site. */
export interface PostReport {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  reason: string;
  /** pending | sent | already | failed */
  status: string;
  error: string | null;
  createdAt: number;
  sentAt: number | null;
}

export interface TagPreview {
  lineCounts: number[];
  postsScanned: number;
  taggedPosts: number;
  posts: TagPreviewPost[];
}

export interface Revision {
  /** The site's revision id, or "local-<time>" for a version cached by the app. */
  id: string;
  edited: number;
  added: number;
  title: string | null;
  html: string | null;
  text: string | null;
  files: MediaFile[];
  links: string[];
  passwords: string[];
}

export interface PostEmbed {
  url: string;
  subject: string | null;
  description: string | null;
  provider: string | null;
}

/** Two versions of a file in a post, as a file rule's twin or pair line found them. */
export interface TwinPair {
  /** The file the line matched, and its word ("Black"). */
  url: string;
  word: string;
  /** The other version, and the word that sets it apart ("White"), if any. */
  twin: string;
  twinWord: string | null;
  /** The line skips `url`. */
  skipped: boolean;
}

export interface SkippedFile {
  url: string;
  reason: string;
  /** Skipped by a twin rule (with merge): the other version's URL. */
  twin?: string;
}

/** Per-creator choices. */
export interface CreatorPrefs {
  /** Don't download the small site-hosted GIF previews this creator posts next to the videos. */
  skipPreviewGifs: boolean;
  /** Don't download RedGifs videos when the post has the video elsewhere (e.g. MEGA); they're fetched if that copy fails. */
  skipRedgifsCopies: boolean;
}

export interface DiskUsage {
  root: string;
  total: number | null;
  free: number | null;
  libraryBytes: number;
  libraryFiles: number;
}

/** Sent as the "move-progress" event while downloads move to a new folder. */
export interface MoveProgress {
  doneBytes: number;
  totalBytes: number;
  /** Rearranging into a new folder pattern: posts done, and of how many. */
  postsDone: number;
  postsTotal: number;
  /** Posts left where they are: no stored details to place them by. */
  postsSkipped: number;
  /** Post folders without library files (post.json and link file only) moved. */
  postsSwept: number;
  files: number;
  conflicts: string[];
  finished: boolean;
  error: string | null;
}

/** Host label for files a post links to on another site (MEGA, Drive...). */
export function externalHost(url: string): string | null {
  const host = url.split("://")[1]?.split(/[/?#]/)[0]?.toLowerCase().replace(/^www\./, "") ?? "";
  if (host === "mega.nz" || host === "mega.co.nz") return "MEGA";
  if (host.endsWith("google.com")) return "Google Drive";
  if (host.endsWith("catbox.moe")) return "catbox";
  if (host.startsWith("pixeldrain.")) return "pixeldrain";
  if (host.endsWith("dropbox.com") || host.endsWith("dropboxusercontent.com")) return "Dropbox";
  if (host.endsWith("redgifs.com")) return "RedGifs";
  if (host === "gofile.io") return "Gofile";
  if (["filen.io", "app.filen.io", "drive.filen.io"].includes(host)) return "Filen";
  if (host === "mediafire.com") return "MediaFire";
  if (/^bunkrr?\.[a-z]+$/.test(host)) return "Bunkr";
  if (host === "krakenfiles.com") return "KrakenFiles";
  if (host === "workupload.com" || host === "en.workupload.com") return "Workupload";
  if (host === "files.fm") return "files.fm";
  if (host === "1drv.ms" || host === "onedrive.live.com") return "OneDrive";
  if (host.endsWith(".catbox.cloud")) return "Catbox Cloud";
  if (host === "webmshare.com" || host === "s1.webmshare.com") return "webmshare";
  if (host === "pixhost.to" || host.endsWith(".pixhost.to")) return "Pixhost";
  if ((host === "pornhub.com" || host.endsWith(".pornhub.com")) && /viewkey=|\/embed\//.test(url)) return "Pornhub";
  if (host.endsWith("patreonusercontent.com")) return "Patreon";
  return null;
}

/** An extracted archive that also holds a file of another post. */
export interface ArchiveRef {
  archiveId: number;
  name: string;
  postId: string;
  postTitle: string | null;
}
export interface ArchiveOverlap {
  archiveId: number;
  /** Files in the archive; 0 = not extracted yet. */
  members: number;
  /** How many of them the creator also posted as loose files. */
  matched: number;
  posts: { postId: string; postTitle: string | null; files: number }[];
}
export interface PostArchiveLinks {
  /** Library id of a file in the post -> archives that contain it. */
  files: Record<number, ArchiveRef[]>;
  archives: ArchiveOverlap[];
}

/** The files an archive was extracted into, read from disk. */
export interface ExtractedListing {
  folder: string;
  files: { relPath: string; name: string; size: number }[];
}

export interface ExtractedDetails {
  path: string;
  size: number;
  width: number | null;
  height: number | null;
  durationMs: number | null;
  sha256: string | null;
  md5: string | null;
  matchingFiles: number | null;
}

export const isArchiveName = (name: string) => /\.(zip|7z|rar)$|\.(?:7z|zip)\.\d+$|\.[rz]\d\d$/i.test(name);

export type ExtractOutcome =
  | { status: "done"; dest: string; files: number; password: string | null; archiveDeleted: boolean }
  | { status: "needsPassword"; tried: number };

/** DMs are stored like posts, with this id prefix. */
export const isDm = (id: string) => id.startsWith("dm-");

/** A post's display title: its title, else the first line of its text (cum.st posts and DMs
 *  have only a caption), else "Direct message" / "Post <id>". */
export function postDisplayTitle(p: { id: string; title: string; text: string }): string {
  const title = p.title.trim();
  if (title) return title;
  const line = p.text.split("\n").map((l) => l.trim()).find((l) => l.length > 0);
  if (line) return line.length > 100 ? `${line.slice(0, 100).trimEnd()}…` : line;
  return isDm(p.id) ? "Direct message" : `Post ${p.id}`;
}

/** A post with no images, videos or other files. */
/** How a post page moves to newer/older posts, handed over by the page that
 * listed it: `ids` is the list as shown there (newest first); `skipText`
 * skips text-only posts in the site's own order. */
export interface PostNav {
  ids?: string[];
  skipText?: boolean;
  /** Opened from one site's list of a creator on several: that site's copy only. */
  only?: boolean;
}

/** One of a creator's other accounts (the same person on another platform). */
export interface LinkedAccount {
  service: string;
  id: string;
  name: string;
  /** Where it opens (null: no enabled site has the platform). */
  site: SiteId | null;
  /** A site's creator list has it. */
  known: boolean;
  /** Enabled mirrors known to have this linked account. */
  availableSites?: SiteId[];
  followed: boolean;
  /** The site that listed the link, "manual" when linked by hand, "" when
   *  linked through another account (or a name match). */
  source: string;
}

export interface LockedLinkPost {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  title: string;
  creatorName: string;
  host: string;
  reason: string;
}

/** A followed creator's possible other account. */
export interface AccountSuggestion {
  /** "linked": a site lists it as the same person; "name": same handle. */
  kind: "linked" | "name";
  site: SiteId;
  service: string;
  creatorId: string;
  name: string;
  other: LinkedAccount;
  otherPostCount: number | null;
  key: string;
}

/** One site's copy of a post. */
export interface PostCopy {
  site: SiteId;
  creatorId: string;
}

/** A post as all of the creator's sites have it: the text of the copy
 * updated last, the files of all of them (each once). */
export type PostDescription = PostCopy & { text: string; html: string | null };
export type MergedPostDetail = Post & { copies: PostCopy[]; textFrom: SiteId; descriptionAlternatives?: PostDescription[] };

/** Text with no files of its own and no links to files on MEGA, Google Drive, catbox, pixeldrain, Dropbox, RedGifs, Gofile and the other supported file hosts. */
export function isTextOnly(p: Post): boolean {
  return p.files.length === 0 && !p.unlistedFiles && !p.coverUrl && !FILE_HOST_LINK.test(`${p.html ?? ""} ${p.text}`);
}

/** Links of the file hosts that get downloaded with a post (as in external.rs). */
const FILE_HOST_LINK =
  /https?:\/\/(?:www\.)?(?:mega\.(?:nz|co\.nz|io)|drive\.google\.com|docs\.google\.com|drive\.usercontent\.google\.com|files\.catbox\.moe|litter\.catbox\.moe|pixeldrain\.(?:com|net)|dropbox\.com|dl\.dropboxusercontent\.com|(?:v3\.|i\.|media\.)?redgifs\.com|gofile\.io|(?:app\.|drive\.)?filen\.io|mediafire\.com|bunkrr?\.[a-z]+|krakenfiles\.com|(?:en\.)?workupload\.com|files\.fm|1drv\.ms|onedrive\.live\.com|(?:[a-z0-9-]+\.)+catbox\.cloud|(?:s1\.)?webmshare\.com|(?:[a-z0-9-]+\.)?pixhost\.to|(?:[a-z0-9-]+\.)?pornhub\.com(?=\/(?:view_video\.php|embed\/))|[a-z0-9-]+\.patreonusercontent\.com)\//i;

export interface Page<T> {
  items: T[];
  offset: number;
  /** Where the next page starts (correct even when items were filtered out). */
  nextOffset: number;
  total: number | null;
  hasMore: boolean;
}

/** A creator across sites: the copy the entry opens, with merged figures. */
export type MergedCreator = Creator & {
  /** Every copy (the opened one included), most recently updated first. */
  copies: Creator[];
};
/** A post across sites: the copy shown, and the other sites that have it. */
export type MergedPost = Post & { alsoOn: SiteId[] };
/** Where each site's feed is up to. */
export type FeedCursor = Partial<Record<SiteId, number>>;
export interface MergedPostPage {
  items: MergedPost[];
  /** For the next page; null at the end. */
  cursor: FeedCursor | null;
  /** Sites that failed this time. */
  errors: string[];
}

export interface CreatorQuery {
  offset?: number;
  limit?: number;
  q?: string;
  service?: string;
  sort?: string;
}

export interface PostQuery {
  offset?: number;
  /** List DMs instead of posts. */
  dms?: boolean;
  q?: string;
  service?: string;
  mediaType?: string;
  sort?: string;
  /** Only posts with this tag. */
  tag?: string;
}

/** A tag and how many posts have it. `tag` is what to filter by (cum.st: the slug). */
export interface TagCount {
  tag: string;
  label: string;
  count: number;
}

/** Does the post have this tag (by its filter value or its label)? */
export function hasTag(p: Post, tag: TagCount | string): boolean {
  const want = typeof tag === "string" ? [tag] : [tag.tag, tag.label];
  return p.tags.some((t) => want.some((w) => w.localeCompare(t, undefined, { sensitivity: "accent" }) === 0));
}

export interface Settings {
  downloadRoot: string;
  creatorTemplate: string;
  postTemplate: string;
  fileTemplate: string;
  writeMetadata: boolean;
  /** Report broken posts to their site for re-import. */
  reportBroken: boolean;
  /** Shortcuts changed from their defaults (action id → binding; "" = off). */
  shortcuts: Record<string, string>;
  viewerReverseWheelNav: boolean;
  viewerReverseWheelZoom: boolean;
  boorus: BooruSettings;
  dateFormat: DateFormat;
  rememberLastPage: boolean;
  copySiteLinks: boolean;
  keepBackgroundAnimations: boolean;
  maxConcurrentDownloads: number;
  paused: boolean;
  /** Hours after a followed creator's last check before it's checked again. */
  checkIntervalHours: number;
  checkAllOnStartup: boolean;
  /** Speed limit for all downloads together, in speedLimitUnit; 0 = no limit. */
  speedLimit: number;
  speedLimitUnit: "MB/s" | "Mbit/s";
  apiMinIntervalMs: number;
  thumbCacheMb: number;
  /** Limit for stored post data (MB); downloaded posts are kept regardless. */
  postCacheMb: number;
  /** Days before a stored post is checked with its site again (0: never on its own). */
  postRecheckDays: number;
  /** Following a creator also follows their linked accounts (other platforms). */
  followLinkedAccounts: boolean;
  /** Read every known creator's linked accounts slowly in the background. */
  mapLinkedAccounts: boolean;
  syncSharedCreatorLinks: boolean;
  baseUrls: Record<string, string>;
  autoCheckUpdates: boolean;
  autoInstallUpdates: boolean;
  /** "stable" or "testing". */
  updateChannel: string;
  /** Back up the database before installing an update. */
  updateBackups: boolean;
  updateBackupsSanitize: boolean;
  updateBackupsKeep: number;
  /** Downloaded videos play muted on post cards instead of the thumbnail. */
  cardVideos: boolean;
  cardVideosMax: number;
  postVideos: boolean;
  dragFileLimitMb: number;
  /** Least seconds between Gofile API requests (plus up to 3 random seconds). */
  gofileSpacingSecs: number;
  /** The sidebar status panel (speed, jobs, downloads, database). */
  statusPanel: boolean;
  /** Speeds in Mb/s instead of MB/s. */
  statusBits: boolean;
  /** The panel's expanded view shows the app's CPU and memory. */
  statusSystem: boolean;
  disabledSites: string[];
  /** "site:service" pairs */
  hiddenServices: string[];
  /** Sidebar order of sites (ids). */
  siteOrder: string[];
  favoritesRefreshHours: number;
  autoFollowFavorites: boolean;
  autoFollowBackfill: boolean;
  autoDownloadFavoritePosts: boolean;
  /** Per-site overrides (site id -> limits); missing sites use their defaults. */
  siteLimits: Partial<Record<string, SiteLimits>>;
  /** Put a stashddl:// link file in each post and creator folder. */
  writeLinkFiles: boolean;
  deleteArchivesAfterExtract: boolean;
  warmExtractedThumbnails: boolean;
  /** Download files posts link to on MEGA, Google Drive, catbox, pixeldrain, Dropbox, RedGifs, Gofile, Filen, MediaFire, Bunkr, KrakenFiles, Workupload, files.fm, OneDrive, Catbox Cloud, webmshare, Pixhost, Pornhub and Patreon. */
  downloadExternalLinks: boolean;
  skipLowerResolutions: boolean;
  smallThumbOverMb: number;
  /** Download sources switched off: site ids (the site's own files) and external host keys. */
  disabledSources: string[];
  /** Hosts left out of the unsupported link host log. */
  ignoredLinkHosts: string[];
  /** Also download files only earlier versions of a post had. */
  downloadEarlierVersions: boolean;
  /** Get each file from whichever site has the same post and room (load sharing). */
  shareDownloadLoad: boolean;
  /** Read favorite and followed creators' posts in the background for their links. */
  scanCreatorLinks: boolean;
  /** How every connection the app makes goes out. */
  proxy: ProxySettings;
  hydrus: HydrusSettings;
}

/** The background read of favorite and followed creators' posts. */
export interface LinkScanStatus {
  running: boolean;
  creators: number;
  /** Posts still to read in full. */
  postsLeft: number;
  current: string | null;
  waiting: string | null;
}

export interface SourceInfo {
  key: string;
  label: string;
  external: boolean;
}

export interface SourceHold {
  source: string;
  label: string;
  reason: string;
  since: number;
  /** Unix seconds. */
  until: number;
}

export interface HoldState {
  sources: SourceHold[];
  disk: { path: string; need: number; free: number | null; since: number } | null;
}

export interface HostExample {
  site: string;
  service: string;
  creatorId: string;
  postId: string;
  link: string;
  seenAt: number;
}

export interface UnsupportedHost {
  host: string;
  posts: number;
  firstSeen: number;
  lastSeen: number;
  examples: HostExample[];
}

export interface SiteLimits {
  /** Files downloading from the site at once. */
  maxFiles: number;
  /** Pause between files (ms). */
  fileGapMs: number;
  /** Pause between API/page requests (ms). */
  apiGapMs: number;
}

/** Result of following one site's favorites on another site. */
export interface CrossImport {
  checked: number;
  found: number;
  followed: number;
  missing: string[];
  failed: string[];
}

/** One site's copy of a creator in a merged row. */
export interface CreatorSite {
  site: SiteId;
  /** Set on a merged row's other accounts (another platform). */
  service?: string;
  creatorId: string;
  followed: boolean;
  /** In the user's favorites on that site. */
  favorited: boolean;
}

/** The network proxy for all of the app's connections. */
export interface ProxySettings {
  /** "system": HTTP_PROXY/HTTPS_PROXY/ALL_PROXY if set; "none": direct; "manual": the fields below. */
  mode: "system" | "none" | "manual";
  scheme: "http" | "https" | "socks5" | "socks5h";
  host: string;
  port: number;
  username: string;
  password: string;
  passwordSaved?: boolean;
  clearPassword?: boolean;
  /** Hosts that connect directly, comma separated. */
  bypass: string;
}

export interface HydrusClient {
  /** Fixed id (empty for a new client; the app fills it in). */
  id: string;
  name: string;
  /** Client API address, e.g. http://127.0.0.1:45869 */
  url: string;
  accessKey: string;
  hasAccessKey?: boolean;
  clearAccessKey?: boolean;
  enabled: boolean;
  /** Tag service the tags go to (service key); empty: "my tags". */
  tagService: string;
  /** Folders with Hydrus's file storage, for reading files from disk. */
  storageRoots: string[];
  /** Local file domains new files go into (service keys); empty: Hydrus's default. */
  fileDomains: string[];
  /** Per tag kind: namespace and tag services, when not the defaults. */
  tagRules: Record<string, TagRule>;
  /** Other configs, for files from given sites and services. */
  presets: HydrusPreset[];
  /** Show files this config sends in a page (tab) of Hydrus. */
  page: boolean;
  pageName: string;
}

/** A client's config for files from some sites and services. */
export interface HydrusPreset {
  id: string;
  name: string;
  /** Site ids; empty: any site. */
  sites: string[];
  /** Services; empty: any service. */
  services: string[];
  /** Empty: the default config's. */
  fileDomains: string[];
  /** Empty: the default config's. */
  tagService: string;
  tagRules: Record<string, TagRule>;
  page: boolean;
  pageName: string;
}

/** How one kind of tag goes to a client. */
export interface TagRule {
  /** Tag service keys; null: the client's tag service; []: not sent. */
  services: string[] | null;
  /** Namespace, when not the usual one. */
  namespace: string | null;
}

/** A kind of tag The Argonaut sends to Hydrus. */
export interface TagKind {
  id: string;
  label: string;
  /** Usual namespace; empty: none to change. */
  namespace: string;
  /** Can go to a public tag repository. */
  public: boolean;
  example: string;
}

/** A creator's own tag options for Hydrus. */
export interface CreatorTags {
  /** Client id → tag service key. */
  tagServices: Record<string, string>;
  extraTags: string[];
  /** Their `creator:` name in Hydrus, when not the site's (also where their siblings lead). */
  hydrusName: string | null;
  /** Client id → config id ("default": the client's default config). */
  presets?: Record<string, string>;
}

export interface HydrusSettings {
  clients: HydrusClient[];
  /** Id of the client files go to unless a creator, post or site says otherwise. */
  defaultClient: string;
  /** Send everything from My creators to the default client. */
  alwaysPush: boolean;
  /** A file deleted in Hydrus isn't downloaded again. */
  skipDeleted: boolean;
  deleteInHydrus: boolean;
  deleteWithHydrus: boolean;
  blockHydrusDeleted: boolean;
  checkAllClients: boolean;
  /** "Import then clean up": delete The Argonaut's copy once Hydrus has the file. */
  cleanUp: boolean;
  /** Per-site defaults: site id → client ids ([] = none). */
  siteClients: Record<string, string[]>;
  /** Archives with more than images and videos: "keep" in The Argonaut, or also "import" as they are. */
  archiveOther: "keep" | "import";
  /** Delete an archive of only images and videos once Hydrus has what was inside. */
  dropMediaArchives: boolean;
}

export type HydrusState = "disabled" | "checking" | "online" | "busy" | "offline" | "unauthorized" | "error";

/** What "Find files Hydrus has" found. */
export interface FoundInHydrus {
  checked: number;
  found: number;
  byUrl: number;
}

export interface HydrusService {
  key: string;
  name: string;
  kind: number;
  kindName: string;
  tagService: boolean;
  tagRepository: boolean;
  /** A local file domain ("my files" and ones added in Hydrus). */
  fileDomain: boolean;
}

export interface HydrusStatus {
  id: string;
  name: string;
  state: HydrusState;
  message: string;
  apiVersion: number | null;
  hydrusVersion: number | null;
  keyName: string | null;
  missingPermissions: string[];
  services: HydrusService[];
  latencyMs: number | null;
  checkedAt: number;
  onlineSince: number | null;
  /** Library files waiting to be sent. */
  pending: number;
  /** Library files this client has. */
  synced: number;
  /** What the sender is doing now ("" when idle). */
  activity: string;
  /** Storage folders known, and how many can't be reached now. */
  folders: number;
  foldersUnreachable: number;
}

export interface FavoriteCreator {
  creator: Creator;
  /** Followed on any of `sites`. */
  followed: boolean;
  /** When The Argonaut first saw it in the favorites (the sites don't say when it was favorited). */
  favoritedAt: number;
  /** Its place in the site's own favorites list. */
  position: number;
  /** The same creator on every site that has them, this one first. */
  sites?: CreatorSite[];
}

export interface FavoritesStatus {
  site: SiteId;
  loggedIn: boolean;
  refreshedAt: number;
  creators: number;
  posts: number;
  error: string | null;
}

export interface LibraryCreator {
  creator: Creator;
  posts: number;
  files: number;
  bytes: number;
  lowqFiles: number;
  lastDownload: number;
  followed: boolean;
}

export interface ManagedCreator {
  site: SiteId;
  service: string;
  creatorId: string;
  name: string;
  avatarUrl: string | null;
  avatarThumbhash: string | null;
  /** Present when followed (on this site; see `subscriptions`). */
  subscription: Subscription | null;
  /** Over all of `sites` (a post the sites share counts once). */
  stats: CreatorStats;
  /** The same creator on every site that has them, this row's own first. */
  sites: CreatorSite[];
  /** Follows of this creator on any of its sites. */
  subscriptions: Subscription[];
  /** The linked accounts' group: rows with the same one are one person. */
  accountGroup: string | null;
  /** The boorus with a search for the creator, with their progress. */
  boorus: CreatorBooru[];
  /** Followed on the boorus. */
  booruFollowed: boolean;
  /** My creators: the person's other accounts (linked), merged into this row. */
  linked?: ManagedCreator[];
}

export interface LibraryPost {
  post: Post;
  state: PostDownloadState | null;
  lastDownload: number;
  /** Size of the post's files on disk. */
  bytes: number;
  /** A booru download. */
  booru?: BooruCard;
}

/** Filters and order for Downloaded → Posts. */
export type SavedGalleryCursor = [number, number, string];

export interface SavedGallerySource {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  booruUrl: string | null;
  booruLabel: string | null;
}

export interface SavedGalleryFile {
  id: number;
  member: string;
  name: string;
  dest: string;
  kind: MediaKind;
  completedAt: number;
  sha256: string | null;
  archiveName: string | null;
  sources: SavedGallerySource[];
}

export interface LibraryQuery {
  site: SiteId | null;
  /** Every word must be in the title, text, tags, creator name or ID. */
  q: string;
  /** Creators as "site:service:id": only these (when any)… */
  include: string[];
  /** …and never these. */
  exclude: string[];
  /** Saved file kinds; GIFs are a separate kind in the Booru tab only. */
  kinds: ("video" | "image" | "gif" | "archive" | "other")[];
  state: "" | "complete" | "partial";
  /** "in": posts with a file in Hydrus; "out": posts with a file Hydrus lacks. */
  hydrus: "" | "in" | "out";
  minFiles: number | null;
  maxFiles: number | null;
  sort: "downloaded" | "published" | "size" | "files" | "duration";
  asc: boolean;
  /** "" (all) | "no" (site posts only) | "only" (booru downloads only). */
  boorus?: "" | "no" | "only";
}

export interface CreatorStats {
  site: SiteId;
  service: string;
  creatorId: string;
  postCount: number | null;
  postsKnown: number;
  latestPost: number;
  images: number;
  videos: number;
  otherFiles: number;
  totalFiles: number;
  totalBytes: number;
  sizedFiles: number;
  postsWithFiles: number;
  completePosts: number;
  partialPosts: number;
  diskBytes: number;
  filesOnDisk: number;
  lowqFiles: number;
  /** Still being worked out: only the post count and what's on disk are set. */
  pending?: boolean;
}

export interface CheckStep {
  name: string;
  ok: boolean;
  ms: number;
  detail: string;
}

export interface SiteCheck {
  site: SiteId;
  steps: CheckStep[];
  ok: boolean;
}

export interface TagSuggestion {
  name: string;
  count: number;
  kind: string;
  remote: boolean;
}

export interface BlockedFile {
  sha256: string;
  name: string;
  site: SiteId | null;
  service: string | null;
  creatorId: string | null;
  postId: string | null;
  url: string | null;
  /** "you", or "hydrus:<client name>" (deleted there). */
  source: string;
  addedAt: number;
}

export interface BlockedPost {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  title: string;
  addedAt: number;
}

/** Skip reasons of blocked files (post page). */
export const BLOCKED_FILE = "blocked by you";
export const BLOCKED_POST = "post blocked by you";

export interface BlacklistEntry {
  site: SiteId;
  service: string;
  creatorId: string;
  name: string;
  addedAt: number;
  avatarUrl: string | null;
}

/** One line of a creator's file rules. */
export interface FileRule {
  keep: boolean;
  text: string;
  regex: boolean;
  /** Only when the post also has the same file without this word. */
  twin: boolean;
  /** With twin: skipped files whose twins are one file are one file too. */
  merge: boolean;
  /** Neither skip nor keep: only pair the versions (both download). */
  pair?: boolean;
}

export interface RuleFile {
  name: string;
  url: string;
  kind: MediaKind;
  thumbUrl: string | null;
  thumbhash: string | null;
  size: number | null;
  libraryId: number | null;
  verdict: "skip" | "keep" | "pair" | "";
  rule: number | null;
  builtin: string | null;
  /** Matched part, as character offsets [start, end) of `label ?? name`. */
  hit: [number, number] | null;
  label: string | null;
  twin: string | null;
}

export interface RulePost {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  postTitle: string;
  published: number;
  files: RuleFile[];
}

/** Versions of a post (tiers, qualities): markers best first; "" = no marker. */
/** A check of the library against the download folder. */
export interface LibraryCheck {
  total: number;
  checked: number;
  missing: number;
  restored: number;
  filled: number;
  unreadable: number;
  found: number;
  running: boolean;
  error?: string | null;
}

export interface LibraryVerification {
  runId: number;
  running: boolean;
  repairing: boolean;
  cancelled: boolean;
  total: number;
  checked: number;
  matched: number;
  mismatched: number;
  archiveMismatched: number;
  missing: number;
  unreadable: number;
  unverified: number;
  changed: number;
  repairable: number;
  examples: string[];
  error?: string | null;
}

export interface VersionRule {
  markers: string[];
  windowHours: number;
  /** joined[i]: marker i is the same tier as the one above (both downloaded). */
  joined?: boolean[];
  /** Also look for the markers in the post's description ("Tier 2 Release"). */
  inText?: boolean;
}

export interface VersionPost {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  title: string;
  published: number;
  rank: number;
  /** The marker the title has, as written in the rule. */
  marker: string;
  kept: boolean;
  note: string | null;
  files: number;
  thumbUrl: string | null;
  thumbhash: string | null;
  onDisk: number;
  onDiskBytes: number;
}

export interface VersionPreview {
  groups: VersionPost[][];
  groupCount: number;
  skipPosts: number;
  skipFiles: number;
  onDisk: number;
  onDiskBytes: number;
  postsScanned: number;
  postsOnSite: number | null;
  sites: SiteId[];
  /** Posts whose description isn't stored yet (rules that look there). */
  withoutText: number;
}

export interface VersionSuggestion {
  site: SiteId;
  service: string;
  creatorId: string;
  name: string;
  avatarUrl: string | null;
  rule: VersionRule;
  source: "reused" | "detected" | "preset";
  groups: number;
  skips: number;
  examples: { titles: [string, number][] }[];
  checkedAt: number;
}

/** A post skipped because a better version of it is downloaded. */
export interface LowerVersion {
  postId: string;
  betterId: string;
  betterTitle: string;
}

export interface VersionResult {
  posts: number;
  files: number;
  bytes: number;
}

export interface FilterPreview {
  posts: RulePost[];
  skipCount: number;
  keepCount: number;
  pairCount: number;
  matchPosts: number;
  ruleCounts: number[];
  gifCount: number;
  redgifsCount: number;
  filesScanned: number;
  postsScanned: number;
  postsOnSite: number | null;
  onDisk: number;
  onDiskBytes: number;
  sites: SiteId[];
  /** Files saving the rules puts on the blacklist, and takes off it. */
  blockAdd: number;
  blockRemove: number;
}

export interface FilterResult {
  files: number;
  bytes: number;
  blocked?: number;
  unblocked?: number;
}

export interface BuildRun {
  number: number;
  version: string;
  title: string;
  status: string;
  conclusion: string | null;
  startedAt: number;
  updatedAt: number;
  url: string;
  step: string | null;
}

export interface BuildStatus {
  building: BuildRun[];
  published: BuildRun[];
  typicalSecs: number | null;
  platform: string | null;
  releaseCheckNumber: number | null;
  error: string | null;
}

export interface UpdateInfo {
  currentVersion: string;
  /** Set on test builds (from a feature branch other than feature/testing), which never update. */
  channel: string | null;
  /** The offered version is older (back from a testing build to stable). */
  downgrade: boolean;
  available: boolean;
  version: string | null;
  notes: string | null;
  date: string | null;
  /** installer: self-installs; portable: swaps its exe; manual: download by hand */
  kind: "installer" | "portable" | "manual";
  releaseUrl: string;
  automaticDeferred?: boolean;
}

export interface Subscription {
  site: SiteId;
  service: string;
  creatorId: string;
  name: string;
  enabled: boolean;
  autoDownload: boolean;
  createdAt: number;
  lastChecked: number;
  lastNewAt: number;
  lastNewCount: number;
  lastError: string | null;
  avatarUrl: string | null;
  avatarThumbhash: string | null;
}

export type DownloadStatus = "queued" | "active" | "paused" | "done" | "failed";

export interface DownloadRow {
  id: number;
  site: SiteId;
  service: string;
  creatorId: string;
  creatorName: string;
  postId: string;
  postTitle: string | null;
  url: string;
  dest: string;
  name: string;
  totalBytes: number | null;
  doneBytes: number;
  status: DownloadStatus;
  error: string | null;
  attempts: number;
  createdAt: number;
  updatedAt: number;
  /** Set when the file is in the library (playable from disk). */
  libraryId: number | null;
  /** Set for a lower-quality stand-in, e.g. "720p". */
  quality: string | null;
  /** The site the file came from when another site's copy of the post was used (load sharing). */
  via: string | null;
}

export interface SiteHealth {
  site: SiteId;
  filesOk: boolean;
  checkedAt: number;
  detail: string;
  /** From a site check (else from a download). */
  checked: boolean;
}

export interface ActivityJob {
  id: number;
  kind: string;
  label: string;
  detail: string;
  done: number;
  /** 0: not known. */
  total: number;
  started: number;
  archive?: { libraryId: number; phase: string; bytesWritten: number; unpackedBytes: number; bytesPerSecond: number };
}

export type DownloadHistoryMetric = "speed" | "data" | "files";
export type DownloadHistoryRange = "minute" | "quarterHour" | "session" | "week" | "month" | "year";
export interface DownloadHistoryData {
  from: number;
  to: number;
  bucketSeconds: number;
  points: [at: number, value: number, seconds: number][];
  total: number;
}

export interface StatusSnapshot {
  jobs: ActivityJob[];
  /** Bytes read from the network: per second now, this session, the peak
   *  and the last two minutes (one a second, oldest first). */
  net: { rate: number; total: number; peak: number; history: number[] };
  db: { waiting: number; inUse: number; held: { area: string; at: string; secs: number }[] };
  usage: { cpu: number; memory: number } | null;
}

export interface QueueSummary {
  queued: number;
  active: number;
  paused: number;
  done: number;
  failed: number;
  bytesDone: number;
}

export interface Progress {
  id: number;
  doneBytes: number;
  totalBytes: number | null;
  speed: number;
}

export interface AccountInfo {
  site: SiteId;
  username: string | null;
  loggedInAt: number | null;
}

export interface HostQuota {
  plan: string;
  used: number | null;
  limit: number | null;
  note: string | null;
}

export interface HostAccountInfo {
  host: string;
  label: string;
  apiKey: boolean;
  username: string | null;
  loggedInAt: number | null;
  quota: HostQuota | null;
  quotaError: string | null;
}

/** The error text the backend sends when MEGA wants the 2FA code. */
export const NEEDS_2FA = "2FA code needed";

export interface IndexStatus {
  site: SiteId;
  creators: number;
  refreshedAt: number;
  refreshing: boolean;
  /** Whether the list has everyone (cum.st's is loaded page by page). */
  complete: boolean;
  /** How many creators with content the site lists (cum.st). */
  total?: number | null;
}

export type CreatorMediaFilter = "photos" | "gifs" | "videos" | "archives" | "extracted" | "other" | "text";

export interface CreatorPostFiles {
  kinds: CreatorMediaFilter[];
  incomplete: boolean;
}

export interface PostDownloadState {
  postId: string;
  /** Files in the post. */
  total: number;
  /** Files fully downloaded and still on disk. */
  done: number;
  /** Files waiting or downloading. */
  queued: number;
  failed: number;
  /** Of `done`, files that are only a lower-quality stand-in. */
  lowq: number;
  state: "complete" | "lowq" | "partial" | "queued" | "none";
  /** The state is the same post's on this other site (nothing of it here). */
  via?: SiteId | null;
  /** Library id of the post's first video on disk. */
  coverVideo?: number | null;
}

export interface LocalFile {
  id: number;
  /** Remote URL, matches MediaFile.url */
  url: string;
  name: string;
  dest: string;
  size: number | null;
  sha256: string | null;
  /** null = original quality, else e.g. "720p" */
  quality: string | null;
  /** For lower-quality files: the original's URL. */
  originalUrl: string | null;
  /** For an archive: the folder it was extracted into (= dest once the
   * archive was deleted after extracting). */
  extractedTo: string | null;
  /** Set for a file of an earlier version of the post. */
  revision: string | null;
  /** Hydrus has this file. */
  inHydrus: boolean;
  /** Only Hydrus has it (The Argonaut's own copy is gone); dest is then the
   * file in Hydrus's storage. */
  hydrusOnly: boolean;
  /** Downloaded through the same post on another site. */
  via?: SiteId;
  /** What sending it to Hydrus ran into or left out (an archive needing a password, …). */
  hydrusNote: string | null;
  /** Only Hydrus has it and it can't be read right now (storage unplugged, Hydrus closed). */
  unreachable: boolean;
}

/** Where a file's Hydrus clients come from. */
export type TargetSource = "post" | "creator" | "site" | "default" | "none";

/** A creator's (postId "") or a post's own Hydrus clients. */
export interface TargetPick {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  clients: string[];
}

export interface ClientCounts {
  clientId: string;
  sent: number;
  waiting: number;
  /** Deleted in Hydrus, archives, files not on disk. */
  notSent: number;
}

export interface CreatorHydrus {
  site: SiteId;
  service: string;
  creatorId: string;
  clients: string[];
  source: TargetSource;
  postPicks: number;
  counts: ClientCounts[];
}

/** What "import then clean up" would delete now (the dry run). */
export interface CleanupPlan {
  files: number;
  bytes: number;
  posts: number;
  sample: string[];
  /** Target clients that are offline: their files wait. */
  offline: string[];
}

export interface CleanupResult {
  files: number;
  bytes: number;
  folders: number;
  /** Not deleted: Hydrus didn't confirm it, or the file changed. */
  kept: number;
  failed: number;
}

export interface StorageInfo {
  portable: boolean;
  appDir: string;
  data: string;
  thumbs: string;
  downloadsBase: string;
  systemData: string;
  downloadRoot: string;
}

export interface JobEvent {
  kind: string;
  key: string;
  message: string;
  done: boolean;
}

/** Stable creator identities in user-owned shareable lists. */
export interface ListCreator {
  site: SiteId;
  service: string;
  id: string;
  name: string;
}
export interface CreatorList {
  id: number;
  name: string;
  creators: ListCreator[];
  hasCover: boolean;
}
export type CreatorListEdit =
  | { action: "create"; name: string }
  | { action: "rename"; id: number; name: string }
  | { action: "delete"; id: number }
  | { action: "add" | "remove"; id: number; creator: ListCreator }
  | { action: "cover"; id: number; path: string | null };

type Ref = { siteId: SiteId; service: string; creatorId: string };

export const api = {
  creatorLists: () => invoke<CreatorList[]>("creator_lists"),
  editCreatorList: (edit: CreatorListEdit) => invoke<number>("edit_creator_list", { edit }),
  creatorListCover: (id: number) => invoke<string | null>("creator_list_cover", { id }),
  exportCreatorList: (id: number, path: string, png: boolean) => invoke<void>("export_creator_list", { id, path, png }),
  importCreatorList: (path: string) => invoke<number>("import_creator_list", { path }),
  browseFileIndex: (posts: { site: SiteId; service: string; creatorId: string; postId: string }[]) =>
    invoke<BrowseFileIndex[]>("browse_file_index", { posts }),
  sites: () => invoke<SiteInfo[]>("get_sites"),
  settings: () => invoke<Settings>("get_settings"),
  saveSettings: (settings: Settings) => invoke<Settings>("save_settings", { settings }),

  searchCreators: (siteId: SiteId, query: CreatorQuery) =>
    invoke<Page<Creator>>("search_creators", { siteId, query }),
  creator: (r: Ref) => invoke<Creator>("get_creator", r),
  creatorPosts: (r: Ref, query: PostQuery) => invoke<Page<Post>>("get_creator_posts", { ...r, query }),
  creatorPostFiles: (r: Ref, postIds: string[], merged: boolean) =>
    invoke<Record<string, CreatorPostFiles>>("creator_post_files", { ...r, postIds, merged }),
  creatorTags: (r: Ref) => invoke<TagCount[]>("creator_tags", r),
  siteTags: (siteId: SiteId) => invoke<TagCount[]>("site_tags", { siteId }),
  posts: (siteId: SiteId, query: PostQuery) => invoke<Page<Post>>("get_posts", { siteId, query }),
  /** Creators of every active site, one entry per creator. */
  searchAllCreators: (query: CreatorQuery) => invoke<Page<MergedCreator>>("search_all_creators", { query }),
  /** The post feeds of every active site, merged newest first. */
  allPosts: (query: PostQuery, cursor: FeedCursor | null) =>
    invoke<MergedPostPage>("get_all_posts", { query, cursor }),
  /** A post (its stored copy when there is one; `force`: ask the site now). */
  post: (r: Ref, postId: string, force = false) => invoke<Post>("get_post", { ...r, postId, force }),
  mergedPost: (r: Ref, postId: string, force = false) => invoke<MergedPostDetail>("get_merged_post", { ...r, postId, force }),
  postStates: (r: Ref, postIds: string[]) =>
    invoke<PostDownloadState[]>("get_post_download_states", { ...r, postIds }),
  archiveLinks: (r: Ref, postId: string) => invoke<PostArchiveLinks>("archive_links", { ...r, postId }),
  localFiles: (r: Ref, postId: string) => invoke<LocalFile[]>("get_local_files", { ...r, postId }),
  openLocalFile: (id: number) => invoke<void>("open_local_file", { id }),
  dragLibraryFiles: (ids: number[], maxBytes: number | null) => invoke<void>("drag_library_files", { ids, maxBytes }),
  openLocalFolder: (id: number) => invoke<void>("open_local_folder", { id }),
  openExtractedFolder: (id: number) => invoke<void>("open_extracted_folder", { id }),
  listExtracted: (id: number) => invoke<ExtractedListing>("list_extracted", { id }),
  removeExtractedMember: (id: number, rel: string, blacklist: boolean) => invoke<void>("remove_extracted_member", { id, rel, blacklist }),
  extractedFileDetails: (id: number, rel: string) => invoke<ExtractedDetails>("extracted_file_details", { id, rel }),
  downloadSources: () => invoke<SourceInfo[]>("download_sources"),
  downloadHolds: () => invoke<HoldState>("download_holds"),
  /** Lift a source's hold, or (no source) the full-drive hold. */
  releaseDownloadHold: (source: string | null) => invoke<void>("release_download_hold", { source }),
  unsupportedHosts: () => invoke<UnsupportedHost[]>("unsupported_hosts"),
  forgetLinkHost: (host: string) => invoke<void>("forget_link_host", { host }),
  exportUnsupportedHosts: (path: string) => invoke<void>("export_unsupported_hosts", { path }),
  linkScanStatus: () => invoke<LinkScanStatus>("link_scan_status"),
  /** Queue the files of one earlier version (or all, without an id). */
  downloadRevision: (r: Ref, postId: string, revision: string | null) =>
    invoke<number>("download_revision", { ...r, postId, revision }),
  externalPicture: (url: string) => invoke<string | null>("external_picture", { url }),
  /** A direct URL to play a file from before it's downloaded (RedGifs). */
  fileElsewhere: (o: { site: SiteId; service: string; creatorId: string; postId: string; sha256?: string | null }, url: string) =>
    invoke<{ site: SiteId; url: string } | null>("file_elsewhere", {
      siteId: o.site,
      service: o.service,
      creatorId: o.creatorId,
      postId: o.postId,
      url,
      sha256: o.sha256 ?? null,
    }),
  externalMedia: (url: string) => invoke<string | null>("external_media", { url }),
  siteIcon: (site: SiteId) => invoke<string | null>("site_icon", { siteId: site }),
  indexStatus: () => invoke<IndexStatus[]>("get_index_status"),
  refreshIndex: (siteId: SiteId) => invoke<number>("refresh_index", { siteId }),

  downloadPost: (r: Ref, postId: string, extractArchives = false) => invoke<number>("download_post", { ...r, postId, extractArchives }),
  downloadPostSelection: (r: Ref, postId: string, allMirrors: boolean, urls: string[], extractAfter = false) =>
    invoke<number>("download_post_selection", { ...r, postId, allMirrors, urls, extractAfter }),
  /** Download a post from every site that has it, each file once. */
  downloadMergedPost: (r: Ref, postId: string, extractArchives = false) => invoke<number>("download_merged_post", { ...r, postId, extractArchives }),
  postQueuedFiles: (service: string, postId: string) =>
    invoke<[string, string | null][]>("post_queued_files", { service, postId }),
  downloadCreator: (r: Ref) => invoke<void>("download_creator", r),
  downloads: (status?: DownloadStatus, limit = 300, offset = 0) =>
    invoke<DownloadRow[]>("list_downloads", { status: status ?? null, limit, offset }),
  downloadSummary: () => invoke<QueueSummary>("download_summary"),
  downloadQueueSources: () => invoke<{ key: string; label: string; paused: boolean; work: number; total: number }[]>("download_queue_sources"),
  setDownloadSourcePaused: (source: string, paused: boolean) => invoke<void>("set_download_source_paused", { source, paused }),
  downloadHistory: (metric: DownloadHistoryMetric, range: DownloadHistoryRange, end: number | null) =>
    invoke<DownloadHistoryData>("download_history", { metric, range, end }),
  statusSnapshot: (system: boolean) => invoke<StatusSnapshot>("status_snapshot", { system }),
  pauseDownload: (id: number) => invoke<void>("pause_download", { id }),
  resumeDownload: (id: number) => invoke<void>("resume_download", { id }),
  removeDownload: (id: number, deleteFile = false) => invoke<void>("remove_download", { id, deleteFile }),
  retryFailed: () => invoke<number>("retry_failed_downloads"),
  /** Remove list entries. "all" also stops running downloads and deletes their partial files; finished files stay on disk. */
  clearDownloads: (scope: "finished" | "failed" | "all", source?: string) => invoke<number>("clear_downloads", { scope, source: source ?? null }),
  setPaused: (paused: boolean) => invoke<Settings>("set_paused", { paused }),

  subscriptions: () => invoke<Subscription[]>("list_subscriptions"),
  isSubscribed: (r: Ref) => invoke<boolean>("is_subscribed", r),
  subscribe: (r: Ref, backfill: boolean, autoDownload = true) =>
    invoke<void>("subscribe", { ...r, backfill, autoDownload }),
  unsubscribe: (r: Ref) => invoke<void>("unsubscribe", r),
  updateSubscription: (r: Ref, patch: { enabled?: boolean; autoDownload?: boolean }) =>
    invoke<void>("update_subscription", { ...r, enabled: patch.enabled ?? null, autoDownload: patch.autoDownload ?? null }),
  syncSubscription: (r: Ref) => invoke<number>("sync_subscription", r),
  syncAll: () => invoke<void>("sync_all"),

  accounts: () => invoke<AccountInfo[]>("get_accounts"),
  login: (siteId: SiteId, username: string, password: string, remember = false) =>
    invoke<void>("login", { siteId, username, password, remember }),
  savedSiteAccounts: (siteId: SiteId) =>
    invoke<{ username: string; failed: string | null }[]>("saved_site_accounts", { siteId }),
  forgetSiteAccount: (siteId: SiteId, username: string) =>
    invoke<void>("forget_site_account", { siteId, username }),
  /** A remembered login for a file-host or Booru form. */
  savedLogin: (kind: LoginKind, target: string) =>
    invoke<{ username: string; failed: string | null } | null>("saved_login", { kind, target }),
  forgetSavedLogin: (kind: LoginKind, target: string) => invoke<void>("forget_saved_login", { kind, target }),
  logout: (siteId: SiteId) => invoke<void>("logout", { siteId }),
  deleteLibraryFile: (id: number, blacklist?: boolean) => invoke<string>("delete_library_file", { id, blacklist }),
  blockViewerAttachment: (r: Ref, postId: string, url: string, merged: boolean) => invoke<void>("block_viewer_attachment", { ...r, postId, url, merged }),
  undeleteFile: (siteId: SiteId, service: string, creatorId: string, postId: string, url: string) =>
    invoke<void>("undelete_file", { siteId, service, creatorId, postId, url }),
  blockFile: (siteId: SiteId, service: string, creatorId: string, postId: string, url: string, name: string, sha256?: string | null) =>
    invoke<void>("block_file", { siteId, service, creatorId, postId, url, name, sha256: sha256 ?? null }),
  unblockFile: (sha256: string) => invoke<void>("unblock_file", { sha256 }),
  blockPost: (siteId: SiteId, service: string, creatorId: string, postId: string, title: string) =>
    invoke<void>("block_post", { siteId, service, creatorId, postId, title }),
  unblockPost: (service: string, postId: string) => invoke<void>("unblock_post", { service, postId }),
  blocks: () => invoke<{ files: BlockedFile[]; posts: BlockedPost[] }>("list_blocks"),
  hostAccounts: (host?: string) => invoke<HostAccountInfo[]>("host_accounts", { host: host ?? null }),
  /** Opens a post's Gofile link in Gofile's own window; files downloaded there are saved to the post. */
  gofilePostLinks: (site: SiteId, service: string, creatorId: string, postId: string) =>
    invoke<{ url: string; caught: number }[]>("gofile_post_links", { site, service, creatorId, postId }),
  openGofileWindow: (site: SiteId, service: string, creatorId: string, postId: string, link: string) =>
    invoke<void>("open_gofile_window", { site, service, creatorId, postId, link }),
  hostLogin: (host: string, username: string, password: string, code?: string, remember = true) =>
    invoke<void>("host_login", { host, username, password, code: code || null, remember }),
  hostLogout: (host: string) => invoke<void>("host_logout", { host }),
  favorites: (siteId: SiteId) => invoke<Creator[]>("get_favorites", { siteId }),
  importFavorites: (siteId: SiteId, backfill: boolean) => invoke<number>("import_favorites", { siteId, backfill }),

  isBlacklisted: (r: Ref) => invoke<boolean>("is_blacklisted", r),
  blacklistAdd: (r: Ref) => invoke<void>("blacklist_add", r),
  blacklistRemove: (r: Ref) => invoke<void>("blacklist_remove", r),
  blacklist: () => invoke<BlacklistEntry[]>("list_blacklist"),
  creatorFolder: (r: Ref) => invoke<string | null>("creator_folder", r),
  openCreatorFolder: (r: Ref) => invoke<void>("open_creator_folder", r),
  creatorPrefs: (r: Ref) => invoke<CreatorPrefs>("creator_prefs", r),
  creatorFilter: (r: Ref) => invoke<FileRule[]>("creator_filter", r),
  filterPreview: (r: Ref, rules: FileRule[], gifs: boolean, redgifs: boolean) =>
    invoke<FilterPreview>("filter_preview", { ...r, rules, gifs, redgifs }),
  setCreatorFilter: (r: Ref, rules: FileRule[]) => invoke<FilterResult>("set_creator_filter", { ...r, rules }),
  /** Tag rules of a creator, or the global ones (no creator). */
  tagLines: (r: Ref | null) => invoke<TagLine[]>("tag_lines", { ...(r ?? {}) }),
  /** Save them; returns how many posts' tags changed. */
  setTagLines: (r: Ref | null, lines: TagLine[]) => invoke<number>("set_tag_lines", { ...(r ?? {}), lines }),
  tagPreview: (r: Ref | null, lines: TagLine[], only: number | null = null) =>
    invoke<TagPreview>("tag_preview", { ...(r ?? {}), lines, only }),
  deleteFilteredFiles: (r: Ref, rules: FileRule[], gifs: boolean, redgifs: boolean) =>
    invoke<FilterResult>("delete_filtered_files", { ...r, rules, gifs, redgifs }),
  openLink: (url: string, prefer: SiteId | null) =>
    invoke<{ site: SiteId; service: string; creatorId: string; postId: string | null } | null>("open_link", { url, prefer }),
  gifSuggestions: () => invoke<GifSuggestion[]>("gif_suggestions"),
  approveGifSuggestion: (r: Ref) => invoke<void>("approve_gif_suggestion", { ...r }),
  dismissGifSuggestion: (r: Ref) => invoke<void>("dismiss_gif_suggestion", { ...r }),
  deletePostsContent: (siteId: SiteId, service: string, creatorId: string, postIds: string[]) =>
    invoke<DeleteResult>("delete_posts_content", { siteId, service, creatorId, postIds }),
  deleteCreatorContent: (r: Ref) => invoke<DeleteResult>("delete_creator_content", { ...r }),
  deleteSkippedFiles: (r: Ref, dryRun: boolean) => invoke<DeleteResult>("delete_skipped_files", { ...r, dryRun }),
  undeletePost: (r: Ref, postId: string) => invoke<number>("undelete_post", { ...r, postId }),
  undeleteCreator: (r: Ref) => invoke<number>("undelete_creator", { ...r }),
  deletedCount: (r: Ref) => invoke<number>("deleted_count", { ...r }),
  checkLibraryFiles: (hash: boolean) => invoke<LibraryCheck>("check_library_files", { hash }),
  libraryCheckStatus: () => invoke<LibraryCheck>("library_check_status"),
  cancelLibraryCheck: () => invoke<void>("cancel_library_check"),
  libraryVerifyStatus: () => invoke<LibraryVerification>("library_verify_status"),
  startLibraryVerify: () => invoke<LibraryVerification>("start_library_verify"),
  cancelLibraryVerify: () => invoke<void>("cancel_library_verify"),
  previewLibraryDuplicates: () => invoke<{
    candidateGroups: number; verifiedGroups: number; verifiedPaths: number;
    additionalPaths: number; potentialBytes: number; unavailableOrChanged: number;
    examples: string[][];
  }>("preview_library_duplicates"),
  repairLibraryMismatches: (runId: number) => invoke<{ queued: number; skipped: number; failed: number }>("repair_library_mismatches", { runId }),
  versionRule: (r: Ref) => invoke<VersionRule | null>("version_rule", r),
  setVersionRule: (r: Ref, rule: VersionRule | null) => invoke<VersionResult>("set_version_rule", { ...r, rule }),
  versionPreview: (r: Ref, rule: VersionRule) => invoke<VersionPreview>("version_preview", { ...r, rule }),
  deleteLowerVersions: (r: Ref) => invoke<VersionResult>("delete_lower_versions", r),
  lowerVersions: (r: Ref, postIds: string[]) => invoke<LowerVersion[]>("lower_versions", { ...r, postIds }),
  versionPlaybackFallback: (r: Ref, postId: string) =>
    invoke<{ site: SiteId; service: string; creatorId: string; postId: string; title: string } | null>("version_playback_fallback", { ...r, postId }),
  versionSuggestion: (r: Ref) => invoke<VersionSuggestion | null>("version_suggestion", r),
  versionCandidates: (r: Ref) => invoke<VersionSuggestion[]>("version_candidates", r),
  lockedLinkPosts: () => invoke<LockedLinkPost[]>("locked_link_posts"),
  versionSuggestions: () => invoke<VersionSuggestion[]>("version_suggestions"),
  checkVersionSuggestions: () => invoke<{ checked: number; found: number }>("check_version_suggestions"),
  dismissVersionSuggestion: (r: Ref) => invoke<void>("dismiss_version_suggestion", r),
  setCreatorPrefs: (r: Ref, prefs: CreatorPrefs) => invoke<void>("set_creator_prefs", { ...r, prefs }),
  networkStatus: () => invoke<NetworkPrefs>("network_status"),
  setNetworkStatus: (change: Partial<NetworkPrefs>) => invoke<NetworkPrefs>("set_network_status", change),
  checkUpdate: () => invoke<UpdateInfo>("check_update"),
  /** The test channel of this build (null for releases). */
  buildChannel: () => invoke<string | null>("build_channel"),
  buildStatus: () => invoke<BuildStatus>("build_status"),
  legacyCredentialCopies: () => invoke<{ copies: Record<string, number>; removed: number; kept: number }>("legacy_credential_copies"),
  removeLegacyCredentialCopies: (target: string | null) =>
    invoke<{ copies: Record<string, number>; removed: number; kept: number }>("remove_legacy_credential_copies", { target }),
  githubTokenActive: () => invoke<boolean>("github_token_active"),
  setGithubToken: (token: string | null) => invoke<boolean>("set_github_token", { token }),
  installUpdate: (version?: string) => invoke<void>("install_update", { version }),
  backupsList: () => invoke<DbBackup[]>("backups_list"),
  exportDatabaseCopy: (path: string, legacy: boolean) =>
    invoke<{ bytes: number; urls: number; mirrorValues: number }>("export_database_copy", { path, legacy }),
  backupNow: () => invoke<DbBackup>("backup_now"),
  backupRestore: (name: string) => invoke<void>("backup_restore", { name }),
  backupsOpenFolder: () => invoke<void>("backups_open_folder"),
  updateInstallNow: () => invoke<void>("update_install_now"),
  updateCancel: () => invoke<void>("update_cancel"),
  updateHoldingQueue: () => invoke<boolean>("update_holding_queue"),
  creatorStats: (r: Ref, merged = false) => invoke<CreatorStats>("creator_stats", { ...r, merged }),
  refreshCreatorPosts: (r: Ref) => invoke<void>("refresh_creator_posts", r),
  forceRefreshCreatorPosts: (r: Ref, merged: boolean) => invoke<void>("force_refresh_creator_posts", { ...r, merged }),
  checkSite: (siteId: SiteId) => invoke<SiteCheck>("check_site", { siteId }),
  siteHealth: () => invoke<SiteHealth[]>("site_health"),
  libraryCreators: (siteId: SiteId | "all", q: string, sort: string) =>
    invoke<LibraryCreator[]>("library_creators", { siteId: siteId === "all" ? null : siteId, q, sort }),
  savedFileGallery: (site: string, cursor: SavedGalleryCursor | null, limit: number) =>
    invoke<{ items: SavedGalleryFile[]; next: SavedGalleryCursor | null }>("saved_file_gallery", { site, cursor, limit }),
  libraryPosts: (query: LibraryQuery, offset: number, limit = 60) =>
    invoke<Page<LibraryPost>>("library_posts", { query, offset, limit }),
  managedCreators: () => invoke<ManagedCreator[]>("managed_creators"),
  /** Look up all of My creators on the other active sites; progress comes as a job. */
  linkAllMyCreators: () => invoke<{ checked: number; found: number; failed: number }>("link_all_my_creators"),
  creatorLibraryPosts: (r: Ref, offset: number, limit = 60, allSites = false) =>
    invoke<Page<LibraryPost>>("creator_library_posts", { ...r, offset, limit, allSites }),
  /** One creator's posts from all of its copies (each post once). */
  mergedCreatorPosts: (r: Ref, query: PostQuery, cursor: FeedCursor | null) =>
    invoke<MergedPostPage>("get_merged_creator_posts", { ...r, query, cursor }),
  /** The creator's copies on the enabled sites, in the sites' order. */
  creatorCopies: (r: Ref) => invoke<[SiteId, string][]>("creator_copies", r),
  /** The site a creator's files come from first (null: the sites' order). */
  changelog: (page: number) => invoke<Release[]>("changelog", { page }),
  fileDetails: (r: Ref, postId: string) => invoke<FileDetails[]>("file_details", { ...r, postId }),
  libraryFileDetails: (id: number) => invoke<FileDetails | null>("library_file_details", { id }),
  libraryArchiveSummary: (id: number) => invoke<ArchiveSummary | null>("library_archive_summary", { id }),
  previewPosts: () => invoke<PreviewPost[]>("preview_posts"),
  postBoorus: (r: Ref, postId: string) => invoke<FileBoorus[]>("post_boorus", { ...r, postId }),
  /** Look the post's files up on the boorus that are on now; the number found. */
  booruLookupPost: (r: Ref, postId: string) => invoke<number>("booru_lookup_post", { ...r, postId }),
  booruStats: () => invoke<BooruStats>("booru_stats"),
  booruTagSuggestions: (word: string, booru: string | null, localOnly = false) =>
    invoke<TagSuggestion[]>("booru_tag_suggestions", { word, booru, localOnly }),
  booruAccountInfo: (booru: BooruKey, respectCooldown = false) => invoke<BooruAccountInfo | null>("booru_account_info", { booru, respectCooldown }),
  /** Shimmie2 and Sankaku login: the session cookies or token (the password is kept only when remembered). */
  booruLogin: (booru: BooruKey, user: string, pass: string, remember = true) => invoke<string>("booru_login", { booru, user, pass, remember }),
  booruSites: () => invoke<BooruSite[]>("booru_sites"),
  /** A booru post's page on the booru, or null for an unknown booru. */
  /** The thumbnail of a post whose list left its file out, read from its page. */
  booruPageThumb: (booru: string, id: string) => invoke<string | null>("booru_page_thumb", { booru, id }),
  booruFileName: (booru: string, id: string, libraryId?: number) => invoke<string | null>("booru_file_name", { booru, id, libraryId }),
  booruPostUrl: (booru: string, id: string) => invoke<string | null>("booru_post_url", { booru, id }),
  /** booru.org's boards (bundled from its Top list), most images first. */
  booruOrgDirectory: () => invoke<BooruOrgBoard[]>("booru_org_directory"),
  /** A booru.org board name as typed (a name or a link), or null. */
  booruOrgName: (input: string) => invoke<string | null>("booru_org_name", { input }),
  /** Forget the boorus' "not found" answers so those files are asked again. */
  booruForgetMisses: () => invoke<number>("booru_forget_misses"),
  /** The creator on each booru that's on, as last checked. */
  creatorBoorus: (service: string, creatorId: string) => invoke<CreatorBooru[]>("creator_boorus", { service, creatorId }),
  /** Find (or check again, when due or forced) the creator on the boorus. */
  creatorBoorusRefresh: (service: string, creatorId: string, names: string[], force = false) =>
    invoke<CreatorBooru[]>("creator_boorus_refresh", { service, creatorId, names, force }),
  /** Set the creator's search on a booru by hand (null: find it again). */
  setCreatorBooruSearch: (service: string, creatorId: string, booru: BooruKey, search: string | null, names: string[]) =>
    invoke<CreatorBooru[]>("set_creator_booru_search", { service, creatorId, booru, search, names }),
  /** A page of the creator's posts on a booru. */
  booruCreatorPosts: (service: string, creatorId: string, booru: BooruKey, cursor: string | null) =>
    invoke<BooruPage>("booru_creator_posts", { service, creatorId, booru, cursor }),
  /** Browse the boorus by tags: one booru, or every booru that is on (merged). */
  booruBrowse: (search: string, booru: string | null, cursor: string | null) =>
    invoke<BooruPage>("booru_browse", { search, booru, cursor }),
  /** Queue browsed posts: under their creator (by booru search), or the search. */
  queueBooruBrowse: (search: string, posts: BooruPost[]) =>
    invoke<BooruQueued>("queue_booru_browse", { search, posts }),
  /** A page of the creator's posts on all of their boorus, each file once. */
  booruCreatorMerged: (service: string, creatorId: string, cursor: string | null) =>
    invoke<BooruPage>("booru_creator_merged", { service, creatorId, cursor }),
  queueBooruPosts: (siteId: SiteId, service: string, creatorId: string, creatorName: string, posts: BooruPost[]) =>
    invoke<BooruQueued>("queue_booru_posts", { siteId, service, creatorId, creatorName, posts }),
  queueBooruCreator: (siteId: SiteId, service: string, creatorId: string, creatorName: string, booru: BooruKey) =>
    invoke<BooruQueued>("queue_booru_creator", { siteId, service, creatorId, creatorName, booru }),
  setBooruBlocked: (booru: BooruKey, postId: string, blocked: boolean) =>
    invoke<void>("set_booru_blocked", { booru, postId, blocked }),
  libraryBoorus: () => invoke<BooruKey[]>("library_boorus"),
  /** The creator's own blacklisted booru tags (on top of the global list). */
  creatorBlockedTags: (service: string, creatorId: string) =>
    invoke<string[]>("creator_blocked_tags", { service, creatorId }),
  setCreatorBlockedTags: (service: string, creatorId: string, tags: string[]) =>
    invoke<void>("set_creator_blocked_tags", { service, creatorId, tags }),
  fileBooruPosts: (libraryId: number | null, md5: string | null, sha256: string | null) =>
    invoke<BooruPost[]>("file_booru_posts", { libraryId, md5, sha256 }),
  booruFollowInfo: (service: string, creatorId: string) =>
    invoke<BooruFollowInfo>("booru_follow_info", { service, creatorId }),
  booruFollow: (siteId: SiteId, service: string, creatorId: string, creatorName: string, backfill: boolean) =>
    invoke<void>("booru_follow", { siteId, service, creatorId, creatorName, backfill }),
  booruUnfollow: (service: string, creatorId: string) => invoke<void>("booru_unfollow", { service, creatorId }),
  logText: (full: boolean) => invoke<LogText>("log_text", { full }),
  openLogFolder: () => invoke<void>("open_log_folder"),
  postReports: () => invoke<PostReport[]>("post_reports"),
  retryPostReports: () => invoke<void>("retry_post_reports"),
  preferredSite: (r: Ref) => invoke<SiteId | null>("preferred_site", r),
  setPreferredSite: (r: Ref, preferred: SiteId | null) => invoke<void>("set_preferred_site", { ...r, preferred }),
  /** The creator's other accounts (read from the sites when not read lately; `force`: now). */
  linkedAccounts: (r: Ref, force = false) => invoke<LinkedAccount[]>("linked_accounts", { ...r, force }),
  accountSuggestions: () => invoke<AccountSuggestion[]>("account_suggestions"),
  dismissSuggestion: (key: string) => invoke<void>("dismiss_suggestion", { key }),
  /** Link the suggested account (and follow it with the creator, when that's on). */
  approveAccountSuggestion: (s: AccountSuggestion) =>
    invoke<void>("approve_account_suggestion", {
      siteId: s.site,
      service: s.service,
      creatorId: s.creatorId,
      otherService: s.other.service,
      otherId: s.other.id,
      otherName: s.other.name,
      key: s.key,
    }),
  checkFollowedLinks: () => invoke<number>("check_followed_links", {}),
  /** How far the background mapping of linked accounts is. */
  linkMapStatus: () => invoke<{ done: number; total: number; grouped: number }>("link_map_status"),
  /** Save the linked accounts found so far to a zip; [links, creators read]. */
  exportLinkedAccounts: (path: string) => invoke<[number, number]>("export_linked_accounts", { path }),
  /** Export only public platform IDs and blacklist entries as JSON. */
  exportSharedCreatorLinks: (path: string) => invoke<[number, number]>("export_shared_creator_links", { path }),
  syncSharedCreatorLinks: () => invoke<{ added: number; blacklisted: number; unchanged: boolean; queriesAdded?: number; queriesBlacklisted?: number; socialAdded?: number; socialBlacklisted?: number }>("sync_shared_creator_links"),
  creatorProfileCacheStats: () => invoke<CreatorProfileCacheStats>("creator_profile_cache_stats"),
  creatorProfilesList: (query: string, offset: number, limit: number) =>
    invoke<CreatorProfilePage>("creator_profiles_list", { query, offset, limit }),
  creatorProfileSetName: (service: string, creatorId: string, mode: "text" | "account" | null, value: string | null) =>
    invoke<void>("creator_profile_set_name", { service, creatorId, mode, value }),
  creatorProfileBlockQuery: (service: string, creatorId: string, booru: BooruKey, query: string) =>
    invoke<void>("creator_profile_block_query", { service, creatorId, booru, query }),
  creatorProfileSetSocial: (service: string, creatorId: string, target: SocialTarget, identifier: string, block: boolean) =>
    invoke<void>("creator_profile_set_social", { service, creatorId, target, identifier, block }),
  creatorProfileSocialLinks: (service: string, creatorId: string) =>
    invoke<CreatorProfileSocial[]>("creator_profile_social_links", { service, creatorId }),
  exportCreatorProfiles: (path: string) => invoke<CreatorProfileCounts>("export_creator_profiles", { path }),
  previewCreatorProfileUpload: () => invoke<CreatorProfileUploadPreview>("preview_creator_profile_upload"),
  submitCreatorProfileUpload: (sha256: string) => invoke<CreatorProfileUploadReceipt>("submit_creator_profile_upload", { sha256 }),
  /** Add linked accounts from an export; [new links, creators read]. */
  importLinkedAccounts: (path: string) => invoke<[number, number]>("import_linked_accounts", { path }),
  /** Take an account out of the creator's group (it stays out when sites list it again). */
  removeLinkedAccount: (siteId: SiteId, service: string, creatorId: string, otherService: string, otherId: string) =>
    invoke<void>("remove_linked_account", { siteId, service, creatorId, otherService, otherId }),
  /** Link an account to the creator by hand; the blacklist always wins. */
  addLinkedAccount: (siteId: SiteId, service: string, creatorId: string, otherService: string, otherId: string, otherName?: string) =>
    invoke<void>("add_linked_account", { siteId, service, creatorId, otherService, otherId, otherName }),
  /** Accounts taken out of the creator's group. */
  removedLinkedAccounts: (siteId: SiteId, service: string, creatorId: string) =>
    invoke<LinkedAccount[]>("removed_linked_accounts", { siteId, service, creatorId }),
  /** Accounts to link by hand: a creator link, "service:id", or a name. */
  findAccounts: (query: string) => invoke<LinkedAccount[]>("find_accounts", { query }),
  /** A platform's small icon (URL). */
  serviceIcon: (service: string) => invoke<string>("service_icon", { service }),
  booruShareStatus: () => invoke<BooruShareStatus>("booru_share_status"),
  booruCacheStats: () => invoke<BooruCacheSnapshot | null>("booru_cache_stats"),
  recountBooruCacheStats: () => invoke<BooruCacheSnapshot>("recount_booru_cache_stats"),
  booruShareProgress: () => invoke<BooruShareProgress | null>("booru_share_progress"),
  setBooruPackFollowed: (booru: string, followed: boolean) =>
    invoke<void>("set_booru_pack_followed", { booru, followed }),
  clearLocalBooruCache: (booru: string) => invoke<number>("clear_local_booru_cache", { booru }),
  downloadBooruPack: (booru: string | null) => invoke<number>("download_booru_pack", { booru }),
  exportBooruCache: (dir: string, booru: string | null = null) => invoke<BooruManifest>("export_booru_cache", { dir, booru }),
  contributionQueueStatus: () => invoke<ContributionQueueStatus>("contribution_queue_status"),
  configureContributionQueue: (sites: string[], automatic: boolean, oneShot = false) => invoke<void>("configure_contribution_queue", { sites, automatic, oneShot }),
  retryContributionSite: (site: string | null) => invoke<number>("retry_contribution_site", { site }),
  setContributionQueuePaused: (paused: boolean) => invoke<void>("set_contribution_queue_paused", { paused }),
  stopContributionQueue: () => invoke<void>("stop_contribution_queue"),
  prepareBooruContribution: (site: string) => invoke<{ preparedId: string; archiveCount: number; replacementCount: number } | null>("prepare_booru_contribution", { site }),
  cacheSubmissionTokenSaved: () => invoke<boolean>("cache_submission_token_saved"),
  setCacheSubmissionToken: (token: string | null) => invoke<boolean>("set_cache_submission_token", { token }),
  submitPreparedBooruContribution: (preparedId: string) => invoke<string>("submit_prepared_booru_contribution", { preparedId }),
  cleanBooruExportArchives: (dir: string, approved: string[] | null) => invoke<BooruArchiveCleanup>("clean_booru_export_archives", { dir, approved }),
  importBooruPacks: (paths: string[]) => invoke<PeerBooruImport>("import_booru_pack", { paths }),
  booruFillStatus: () => invoke<FillStatus>("booru_fill_status"),
  booruScanStatus: (booru: string) =>
    invoke<{ enabled: boolean; latestCompletedDay: string; nextDayCutoff: number; windows: { key: string; state: string; page: number; seen: number; cached: number; problem?: string; manualReviewed: boolean; checks: number; emptyChecks: number }[] }>("booru_scan_status", { booru }),
  setBooruScanQueued: (booru: string, key: string, queued: boolean, rescan = false) =>
    invoke<void>("set_booru_scan_queued", { booru, key, queued, rescan }),
  markBooruScanWindowReviewed: (booru: string, key: string, reviewed: boolean) =>
    invoke<void>("mark_booru_scan_window_reviewed", { booru, key, reviewed }),
  queueBooruScanRange: (booru: string, start: string, end: string) =>
    invoke<number>("queue_booru_scan_range", { booru, start, end }),
  booruScanPosts: (booru: string, key: string, after: string | null) =>
    invoke<{ sourceId: string; postId?: string; checked: boolean }[]>("booru_scan_posts", { booru, key, after }),
  booruCachedGapRanges: (booru: string, afterId: string | null) =>
    invoke<BooruCachedGapRanges>("booru_cached_gap_ranges", { booru, afterId }),
  exportBooruGaps: (booru: string, urls: boolean, expectedCount: string, path: string | null) =>
    invoke<string | null>("export_booru_gaps", { booru, urls, expectedCount, path }),
  clearBooruGapQueue: (booru: string) => invoke<number>("clear_booru_gap_queue", { booru }),
  queueBooruGapCheck: (range: { booru: string; lowId: number; highId: number }) =>
    invoke<void>("queue_booru_gap_check", range),
  queueBooruGapChecks: (args: { booru: string; ranges: BooruGapQueueRange[] }) =>
    invoke<BooruGapQueueBatch>("queue_booru_gap_checks", args),
  booruTagCreators: () => invoke<TagCreator[]>("booru_tag_creators"),
  booruStates: (asks: { booru: string; id: string; md5: string | null }[]) =>
    invoke<{ booru: string; id: string; downloaded: boolean; libraryId: number | null; queued: boolean }[]>("booru_states", { asks }),
  booruLink: (url: string) => invoke<[BooruKey, string] | null>("booru_link", { url }),
  resolveLinks: (siteId: SiteId, creatorId: string, urls: string[]) =>
    invoke<{ url: string; target: { site: SiteId; service: string; creatorId: string; postId: string } | null }[]>(
      "resolve_links",
      { siteId, creatorId, urls },
    ),
  extractArchive: (id: number, password?: string) => invoke<ExtractOutcome>("extract_archive", { id, password: password ?? null }),
  takePendingRoute: () => invoke<string | null>("take_pending_route"),
  favoritesStatus: () => invoke<FavoritesStatus[]>("favorites_status"),
  refreshFavorites: (siteId?: SiteId) => invoke<void>("refresh_favorites", { siteId: siteId ?? null }),
  favoriteCreators: (includeFollowed = false) => invoke<FavoriteCreator[]>("favorite_creators_list", { includeFollowed }),
  favoritePosts: () => invoke<LibraryPost[]>("favorite_posts_list"),
  /** The same creator on the other sites (matched by the platform's own ID or vanity name). */
  creatorCounterparts: (r: Ref) => invoke<Creator[]>("creator_counterparts", r),
  crossFollowFavorites: (from: SiteId, to: SiteId, backfill: boolean) =>
    invoke<CrossImport>("cross_follow_favorites", { from, to, backfill }),
  followAllFavorites: (backfill: boolean) => invoke<number>("follow_all_favorites", { backfill }),
  downloadFavoritePosts: () => invoke<number>("download_favorite_posts"),
  storageInfo: () => invoke<StorageInfo>("storage_info"),
  setPortable: (portable: boolean) => invoke<void>("set_portable", { portable }),
  libraryThumbnailMigration: (choice: boolean | null = null) =>
    invoke<{ offer: boolean; converted: number; kept: number }>("library_thumbnail_migration", { choice }),
  cacheInfo: () =>
    invoke<{
      thumbBytes: number;
      thumbsDir: string;
      libraryThumbs: Omit<DiskUsage, "libraryFiles">;
      postBytes: number;
      postKeptBytes: number;
    }>("cache_info"),
  /** How full the drive of the download folder (or of `path`) is. */
  diskUsage: (path?: string) => invoke<DiskUsage>("disk_usage", { path: path ?? null }),
  /** Use another download folder, moving the downloads there first when `moveFiles`. */
  changeDownloadRoot: (path: string, moveFiles: boolean) =>
    invoke<MoveProgress>("change_download_root", { path, moveFiles }),
  /** Move what's downloaded into a new folder pattern (counts in the result are posts). */
  /** Try a proxy setting before saving it; says which site answered how fast. */
  testProxy: (proxy: ProxySettings) => invoke<string>("test_proxy", { proxy }),
  hydrusStatus: () => invoke<HydrusStatus[]>("hydrus_status"),
  hydrusTest: (client: HydrusClient) => invoke<HydrusStatus>("hydrus_test", { client }),
  hydrusRequestAccess: (url: string, name: string) => invoke<string>("hydrus_request_access", { url, name }),
  hydrusRecheck: () => invoke<void>("hydrus_recheck"),
  hydrusRebuildFolders: (id: string) => invoke<[number, number]>("hydrus_rebuild_folders", { id }),
  hydrusResend: (id: string) => invoke<void>("hydrus_resend", { id }),
  hydrusRecheckFiles: (id: string) => invoke<void>("hydrus_recheck_files", { id }),
  hydrusFindFiles: (id: string) => invoke<FoundInHydrus>("hydrus_find_files", { id }),
  hydrusTagKinds: () => invoke<TagKind[]>("hydrus_tag_kinds"),
  /** Save the creator siblings .txt; returns the number of pairs. */
  hydrusExportSiblings: (path: string) => invoke<number>("hydrus_export_siblings", { path }),
  hydrusCreatorTags: (r: Ref) => invoke<CreatorTags>("hydrus_creator_tags", { ...r }),
  hydrusSetCreatorTags: (r: Ref, tags: CreatorTags) =>
    invoke<void>("hydrus_set_creator_tags", { ...r, tags }),
  hydrusPicks: () => invoke<TargetPick[]>("hydrus_picks"),
  /** null: back to the site's or the default client. */
  hydrusSetCreatorClients: (r: Ref, clients: string[] | null) =>
    invoke<void>("hydrus_set_creator_clients", { ...r, clients }),
  /** null: back to the creator's. */
  hydrusSetPostClients: (r: Ref, postId: string, clients: string[] | null) =>
    invoke<void>("hydrus_set_post_clients", { ...r, postId, clients }),
  hydrusCreatorOverview: () => invoke<CreatorHydrus[]>("hydrus_creator_overview"),
  hydrusCleanupPreview: () => invoke<CleanupPlan>("hydrus_cleanup_preview"),
  hydrusCleanupRun: () => invoke<CleanupResult>("hydrus_cleanup_run"),
  relayoutLibrary: (creatorTemplate: string, postTemplate: string, fileTemplate: string, again = false) =>
    invoke<MoveProgress>("relayout_library", { creatorTemplate, postTemplate, fileTemplate, again }),
  clearCache: () => invoke<void>("clear_cache"),
};

/** A creator to suggest "Hide preview GIFs" for: posts with a GIF next to a video. */
export interface GifSuggestion {
  site: SiteId;
  service: string;
  creatorId: string;
  name: string;
  avatarUrl: string | null;
  posts: number;
  gifs: number;
  examples: string[];
}

/** What a delete removed (or, for a dry run, would remove). */
export interface DeleteResult {
  files: number;
  bytes: number;
  posts: number;
}

export const ref = (siteId: SiteId, service: string, creatorId: string): Ref => ({ siteId, service, creatorId });

/** Flatten infinite-query pages, dropping repeats (feeds shift while paging). */
export function uniquePages<T>(pages: readonly { items: readonly T[] }[] | undefined, key: (item: T) => string): T[] {
  const seen = new Set<string>();
  const out: T[] = [];
  for (const p of pages ?? []) {
    for (const item of p.items) {
      const k = key(item);
      if (!seen.has(k)) {
        seen.add(k);
        out.push(item);
      }
    }
  }
  return out;
}

/** A mirror-site creator whose artist tag on a booru is known. */
export interface TagCreator {
  booru: string;
  /** The booru search, lowercase. */
  search: string;
  site: string;
  service: string;
  creatorId: string;
  name: string;
  followed: boolean;
}

export type LoginKind = "site" | "host" | "booru";

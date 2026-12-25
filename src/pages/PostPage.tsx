import { groupSplitParts, splitPart } from "../lib/multipart";
import { useEffect, useMemo, useRef, useState, type MouseEvent } from "react";
import { usePersistent } from "../lib/usePersistent";
import { ask } from "../lib/ask";
import { ArchiveGlyph, FileIcon, FolderGlyph } from "../components/FileIcon";
import { SITE_LABELS } from "../lib/site";
import { Link, useLocation, useNavigate, useParams, useSearchParams } from "react-router-dom";
import { canGoBack, useBackspace } from "../lib/useBackspace";
import { useOverlayClose } from "../lib/overlay";
import { appCreatorPath, appPostPath, useGoUp } from "../lib/nav";
import { useMutation, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl, revealItemInDir } from "@tauri-apps/plugin-opener";
import { api, BLOCKED_FILE, BLOCKED_POST, externalHost, isArchiveName, isDm, postDisplayTitle, ref, isTextOnly, type ArchiveOverlap, type AutoTags, type JobEvent, type LocalFile, type MediaFile, type MergedPostDetail, type Post, type PostCopy, type PostEmbed, type PostNav, type SiteId, type TwinPair } from "../lib/api";
import { isSiteId, postPath, siteUrl, useSites } from "../lib/site";
import { cached, formatBytes, formatDate, formatDateTime, formatDuration, localSrc, remote, thumbSrc, viewKind } from "../lib/media";
import { LoopVideo } from "../components/LoopVideo";
import { JustifiedRows } from "../components/JustifiedRows";
import { ExtractedView } from "../components/ExtractedView";
import { useTauriEvent } from "../lib/events";
import { useStatusSnapshot } from "../lib/status";
import { ArchiveJobProgress } from "../components/ArchiveJobProgress";
import { selectPostDescription } from "../lib/sanitize";
import { Thumb } from "../components/Thumb";
import { VideoStill } from "../components/VideoStill";
import { FeatureMedia } from "../components/FeatureMedia";
import { PostHydrusPicker } from "../components/HydrusPicker";
import { MediaViewer, type ViewerItem } from "../components/MediaViewer";
import { ShareDrag } from "../components/ShareDrag";
import { PostBody } from "../components/PostBody";
import { EarlierVersions } from "../components/EarlierVersions";
import { appPageLink, usePageLink } from "../lib/clipboard";
import { PageCopyButtons } from "../components/PageCopyButtons";
import { notify } from "../components/Toasts";
import { blockPost, deletePostFiles } from "../components/PostMenu";
import { canDownloadAndExtract, FileBlockMenu, type FileBlockMenuState } from "../components/FileBlockMenu";
import { refreshLibrary } from "../components/CreatorMenu";
import { SourceIcon } from "../components/SourceIcon";
import { PostSites } from "../components/CreatorSites";
import { fileDetailsKey, PostFileDetails, SkippedFileGroup } from "../components/FileDetails";
import { PostBoorus } from "../components/Boorus";
import { inTextField, isKey, showBinding, useShortcuts } from "../lib/shortcuts";


interface PostLinkProgress {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
  host: string;
  linkIndex: number;
  phase: "checking" | "password" | "listing" | "found" | "verified" | "locked" | "timeout" | "rate-limit" | "failed";
  count: number;
}

function LinkLookupStatus({ links }: { links: PostLinkProgress[] }) {
  if (!links.length) return null;
  const description = (link: PostLinkProgress) => {
    switch (link.phase) {
      case "checking": return "Checking link…";
      case "password": return "Trying a password from the post…";
      case "listing": return link.count ? `Listing files… ${link.count.toLocaleString()} found so far` : "Link opened. Listing files…";
      case "found": return link.count ? `Listed ${link.count.toLocaleString()} file${link.count === 1 ? "" : "s"}` : "Link opened, but no files were listed";
      case "verified": return `Password verified · ${link.count.toLocaleString()} files listed`;
      case "locked": return "Password required or none of the known passwords opened this link";
      case "timeout": return "Listing timed out. Try Refresh in a few minutes";
      case "rate-limit": return "The host asked The Argonaut to slow down";
      case "failed": return "Couldn’t open this link";
    }
  };
  return (
    <section className="card stack" aria-label="External link lookup" aria-live="polite">
      {links.map((link) => (
        <div className="row gap wrap small" key={`${link.site}:${link.creatorId}:${link.linkIndex}`}>
          {["checking", "password", "listing"].includes(link.phase) && <span aria-hidden="true" className="spinner" />}
          <b>{link.host} · Link {link.linkIndex + 1}</b>
          <span className="muted">{SITE_LABELS[link.site]}</span>
          <span>{description(link)}</span>
        </div>
      ))}
    </section>
  );
}

/** The skip reason the backend gives files the user deleted by hand. */
const DELETED = "deleted by you";

/** One file of a post as shown: the same file from several sources (the
 * site and MEGA, say) is one entry. */
interface FileGroup {
  /** The source whose name and picture are shown. */
  file: MediaFile;
  /** Shown as one tile with another version of it (file rules' twins). */
  version?: VersionTile;
  /** Every source of this file, `file` first. */
  sources: MediaFile[];
  local?: LocalFile;
  /** Set when every source is skipped. */
  skipReason?: string;
  multipart?: { parts: FileGroup[]; total: number; downloaded: number };
}

// Encrypted share URLs need the downloader; the viewer can't stream them.
const needsDownload = (g: FileGroup) => (!g.local || g.local.unreachable) && ["MEGA", "Filen"].includes(externalHost(g.file.url) ?? "");
const extractedFolder = (g: FileGroup) => g.local && !g.local.unreachable && isArchiveName(g.local.name) ? g.local.extractedTo : null;
const canView = (g: FileGroup) => !!extractedFolder(g) || (inViewer(g.file) && !needsDownload(g));

/** A tile holding two versions of a file: the main one (kept, shown first)
 * and the other (e.g. the one a twin line skips), switched on the tile. */
interface VersionTile {
  main: FileGroup;
  other: FileGroup;
  mainLabel: string;
  otherLabel: string;
  showingOther: boolean;
}

/** Put each pair of versions the file rules found into one tile: the
 * version that's kept shows, the other one is a switch away. */
function pairVersions(
  wanted: FileGroup[],
  skippedGroups: FileGroup[],
  pairs: TwinPair[],
  showing: Set<string>,
): { wanted: FileGroup[]; skippedGroups: FileGroup[]; paired: number } {
  const all = [...wanted, ...skippedGroups];
  const groupOf = new Map<string, FileGroup>();
  for (const g of all) for (const f of g.sources) groupOf.set(f.url, g);
  const used = new Set<FileGroup>();
  const tiles = new Map<FileGroup, VersionTile>();
  const hidden = new Set<FileGroup>();
  for (const v of pairs) {
    const a = groupOf.get(v.url);
    const b = groupOf.get(v.twin);
    if (!a || !b || a === b || a.multipart || b.multipart || used.has(a) || used.has(b)) continue;
    // The kept one is the main version; with both kept (or both skipped),
    // the one without the line's word.
    const aMain = !!b.skipReason && !a.skipReason;
    const [main, other] = aMain ? [a, b] : [b, a];
    const labelA = v.word;
    const labelB = v.twinWord ?? "Plain";
    used.add(a);
    used.add(b);
    hidden.add(other);
    tiles.set(main, {
      main,
      other,
      mainLabel: aMain ? labelA : labelB,
      otherLabel: aMain ? labelB : labelA,
      showingOther: showing.has(main.file.url),
    });
  }
  const shown = (g: FileGroup): FileGroup => {
    const t = tiles.get(g);
    if (!t) return g;
    return { ...(t.showingOther ? t.other : t.main), version: t };
  };
  return {
    wanted: wanted.filter((g) => !hidden.has(g)).map(shown),
    skippedGroups: skippedGroups.filter((g) => !hidden.has(g)).map(shown),
    paired: tiles.size,
  };
}

/** Hosts that make up file names; a source with the real name is shown instead. */
const MADE_UP_NAMES = new Set(["catbox", "RedGifs"]);

// By name, but archives last: a zip sits after the pictures and videos
// whatever it is called.
const byName = (a: FileGroup, b: FileGroup) =>
  Number(isArchiveName(a.file.name)) - Number(isArchiveName(b.file.name)) ||
  a.file.name.localeCompare(b.file.name, undefined, { numeric: true, sensitivity: "base" });

/** Group a post's files that are the same file: downloaded to the same
 * place (a copy found to be identical by size and hash), or with the same
 * SHA-256. Wanted files come first, by name; skipped ones after, by name
 * (archives last in each). */
function groupFileCopies(
  files: MediaFile[],
  localByUrl: Map<string, LocalFile>,
  skipped: Map<string, string>,
  twins: Map<string, string> = new Map(),
): { wanted: FileGroup[]; skippedGroups: FileGroup[] } {
  const lists: MediaFile[][] = [];
  const byKey = new Map<string, number>();
  for (const f of files) {
    const l = localByUrl.get(f.url);
    const keys = [l && !l.quality ? `dest:${l.dest}` : null, f.sha256 ? `sha:${f.sha256.toLowerCase()}` : null].filter(
      (k): k is string => !!k,
    );
    const at = keys.map((k) => byKey.get(k)).find((i) => i !== undefined);
    const i = at ?? lists.push([]) - 1;
    lists[i].push(f);
    for (const k of keys) if (!byKey.has(k)) byKey.set(k, i);
  }
  // Files a twin rule skipped (never downloaded, so nothing proves two are
  // the same): when their twins are one file on two hosts, they are too.
  // E.g. "Scene (Black).mp4" on MEGA and on Drive, next to "Scene (White)"
  // on both, which was downloaded and found identical.
  const listOf = new Map<string, number>();
  lists.forEach((list, i) => list.forEach((f) => listOf.set(f.url, i)));
  const byTwin = new Map<string, number>();
  for (let i = 0; i < lists.length; i++) {
    const list = lists[i];
    if (list.length !== 1) continue;
    const twin = twins.get(list[0].url);
    const at = twin ? listOf.get(twin) : undefined;
    if (at === undefined || lists[at].length < 2) continue;
    const key = `${at}|${skipped.get(list[0].url)}`;
    const into = byTwin.get(key);
    if (into === undefined) byTwin.set(key, i);
    else {
      lists[into].push(list[0]);
      lists[i] = [];
    }
  }
  for (let i = lists.length - 1; i >= 0; i--) if (!lists[i].length) lists.splice(i, 1);
  const rank = (f: MediaFile) =>
    (skipped.has(f.url) ? 4 : 0) + (MADE_UP_NAMES.has(externalHost(f.url) ?? "") ? 2 : 0) + (externalHost(f.url) ? 1 : 0);
  const groups = lists.map((list): FileGroup => {
    const file = [...list].sort((a, b) => rank(a) - rank(b))[0];
    const sources = [file, ...list.filter((f) => f !== file)];
    const locals = sources.map((f) => localByUrl.get(f.url)).filter((l): l is LocalFile => !!l);
    return {
      file,
      sources,
      local: locals.find((l) => !l.quality) ?? locals[0],
      skipReason: sources.every((f) => skipped.has(f.url)) ? skipped.get(file.url) : undefined,
    };
  });
  return {
    wanted: groups.filter((g) => !g.skipReason).sort(byName),
    skippedGroups: groups.filter((g) => g.skipReason).sort(byName),
  };
}
/** A split archive is one tile, not multiple mirror copies. Retain each
 * volume's real source, local record and skip status for downloads. */
function groupFiles(files: MediaFile[], localByUrl: Map<string, LocalFile>, skipped: Map<string, string>, twins: Map<string, string> = new Map()) {
  const { plain, groups } = groupSplitParts(files, (f) => f.name);
  const result = groupFileCopies(plain, localByUrl, skipped, twins);
  for (const { stem, ext, parts } of groups.values()) {
    const entries = [...parts.entries()].sort(([a], [b]) => a - b).map(([, copies]) => {
      const grouped = groupFileCopies(copies, localByUrl, skipped);
      return grouped.wanted.find((g) => g.local) ?? grouped.wanted[0] ?? grouped.skippedGroups[0];
    });
    const total = Math.max(...parts.keys());
    const downloaded = entries.filter((g) => g.local && !g.local.unreachable && !g.local.hydrusOnly).length;
    const first = entries[0];
    const local = entries.find((g) => g.local?.extractedTo)?.local
      ?? (downloaded === total ? first.local : undefined);
    const skipReason = entries.every((g) => g.skipReason) ? first.skipReason : undefined;
    const group: FileGroup = {
      file: { ...first.file, name: `${stem}.${ext === "z" ? "zip" : ext}`, size: entries.reduce((sum, g) => sum + (g.file.size ?? 0), 0) },
      sources: first.sources, local, skipReason, multipart: { parts: entries, total, downloaded }
    };
    (skipReason ? result.skippedGroups : result.wanted).push(group);
  }
  result.wanted.sort(byName);
  result.skippedGroups.sort(byName);
  return result;
}

const missingGroupUrls = (g: FileGroup) => g.multipart
  ? g.multipart.parts.filter((part) => !part.local && !part.skipReason).map((part) => part.file.url)
  : !g.local && !g.skipReason ? [g.file.url] : [];

/** After a tile switched versions: seek its new video (once it's there)
 * to `time`, so the two versions swap at the same frame. */
function carryTime(key: string, time: number, paused: boolean) {
  let tries = 0;
  const seek = () => {
    const v = [...document.querySelectorAll<HTMLElement>("[data-version]")]
      .find((el) => el.dataset.version === key)
      ?.querySelector<HTMLVideoElement>("video:not(.kept-version)");
    if (!v) {
      if (++tries < 40) window.setTimeout(seek, 50);
      return;
    }
    const go = () => {
      v.currentTime = time;
      if (paused) v.pause();
    };
    if (v.readyState >= 1) go();
    else v.addEventListener("loadedmetadata", go, { once: true });
  };
  window.setTimeout(seek, 0);
}

/** Kinds the media viewer shows. */
const inViewer = (f: { kind: MediaFile["kind"]; name: string }) => ["image", "video", "audio", "pdf"].includes(viewKind(f.kind, f.name));
/** Posts loaded ahead the way the user is moving. */
const AHEAD = 3;
/** How long a post loaded ahead counts as fresh. */
const PREFETCH_FRESH = 5 * 60_000;
/** The way the user last moved between posts (older by default). */
let travel: "newer" | "older" = "older";

/** "✓ local", or a Hydrus label when Hydrus has the file too, or only Hydrus does. */
function localBadge(l: LocalFile, showVia = true) {
  if (!showVia) l = { ...l, via: undefined };
  const note = l.hydrusNote ? `\nHydrus: ${l.hydrusNote}` : "";
  if (l.unreachable)
    return (
      <span className="badge warn local-badge" title={`Only in Hydrus, and its storage and API can't be reached right now (drive unplugged, Hydrus closed). Not missing: it shows again once Hydrus is back.\n${l.dest}${note}`}>
        Hydrus · not reachable
      </span>
    );
  if (l.hydrusOnly)
    return (
      <span className="badge ok local-badge" title={`Only in Hydrus: read from its storage\n${l.dest}${note}`}>
        ✓ Hydrus
      </span>
    );
  if (l.quality && l.originalUrl && !l.dest.includes(" [LQ "))
    return (
      <span
        className="badge warn local-badge"
        title={`Downloaded in place of another file of this post that failed to download (${l.quality} version). Replaced if that one arrives later.\n${l.dest}${note}`}
      >
        ✓ local · stand-in
      </span>
    );
  return (
    <>
      <span
        className="badge ok local-badge"
        title={[l.via && `Downloaded through the same post on ${SITE_LABELS[l.via]}`, l.inHydrus && "On disk and in Hydrus", l.dest].filter(Boolean).join("\n") + note}
      >
        {l.inHydrus ? "✓ local · Hydrus" : "✓ local"}
        {l.via ? ` · via ${SITE_LABELS[l.via]}` : ""}
      </span>
      {l.hydrusNote && <span className="muted small hydrus-note">Hydrus: {l.hydrusNote}</span>}
    </>
  );
}

export function PostPage() {
  const params = useParams();
  const site = isSiteId(params.site) ? params.site : "kemono";
  const { service = "", creatorId = "", postId = "" } = params;
  const r = ref(site, service, creatorId);
  const sites = useSites().data;
  const info = sites?.find((s) => s.id === site);
  const pageLinks = {
    app: appPageLink(site, service, creatorId, postId),
    site: info ? siteUrl(info, postPath(site, service, creatorId, postId)) : null,
  };
  usePageLink(pageLinks.app, pageLinks.site);
  const nav = useNavigate();
  const [viewing, setViewing] = useState<number | null>(null);
  const previewRoot = useRef<HTMLDivElement>(null);
  const [visibleVideos, setVisibleVideos] = useState<string[]>([]);
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings, staleTime: Infinity });
  const postVideos = settings.data?.postVideos ?? false;
  const videoLimit = settings.data?.cardVideosMax ?? 0;
  const keys = useShortcuts();
  const [showDetails, setShowDetails] = usePersistent("post-file-details", false);
  const [compactSkipped, setCompactSkipped] = usePersistent("post-compact-skipped", false);
  const [fileMenu, setFileMenu] = useState<FileBlockMenuState | null>(null);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [extractArchives, setExtractArchives] = useState(false);
  const selectionAnchor = useRef<string | null>(null);
  useEffect(() => {
    setSelected(new Set());
    setExtractArchives(false);
    selectionAnchor.current = null;
    setFileMenu(null);
  }, [site, service, creatorId, postId]);
  // An extracted archive's files, shown over the page.
  const [browsing, setBrowsing] = useState<{ id: number; name: string } | null>(null);
  // Shapes of large previews learned from the pictures themselves (when the
  // site gave no size), for the row layout.
  const [learnedRatio, setLearnedRatio] = useState<Record<string, number>>({});

  // Backspace closes the viewer or the overlay, else goes back a page.
  // The creator link goes up to where the post was opened from (with its filters
  // and scroll position), or to the creator page. The creator link does
  // the same when the post was opened from that creator's page, and opens
  // the creator page fresh otherwise.
  const creatorPath = appCreatorPath(site, service, creatorId);
  const goUp = useGoUp();
  const goBack = useNavigate();
  // Shown over another page: Backspace closes it, back to that page.
  const closeOverlay = useOverlayClose();
  useBackspace(() => {
    if (viewing != null) setViewing(null);
    else if (closeOverlay) closeOverlay();
    else if (canGoBack()) goBack(-1);
  });

  // A creator on several sites: the post as all of them have it, unless
  // opened from one site's list (or that site's icon here).
  const location = useLocation();
  const opened = location.state as {
    only?: boolean;
    postNav?: PostNav;
    sourcePicker?: { service: string; postId: string; copies: PostCopy[]; anchor: PostCopy };
  } | null;
  const copies = useQuery({ queryKey: ["creatorCopies", site, service, creatorId], queryFn: () => api.creatorCopies(r), staleTime: 300_000 });
  const merged = (copies.data?.length ?? 0) > 1 && !(opened?.only ?? opened?.postNav?.only);
  const [linkLookups, setLinkLookups] = useState<Record<string, PostLinkProgress>>({});
  useEffect(() => setLinkLookups({}), [site, service, creatorId, postId, merged]);
  useTauriEvent<PostLinkProgress>("post-link-progress", (ev) => {
    if (ev.service !== service || ev.postId !== postId) return;
    const own = ev.site === site && ev.creatorId === creatorId;
    if (!own && !(merged && copies.data?.some(([s, id]) => s === ev.site && id === ev.creatorId))) return;
    const key = `${ev.site}:${ev.creatorId}:${ev.linkIndex}`;
    setLinkLookups((old) => {
      const last = old[key];
      return last?.phase === ev.phase && last.count === ev.count ? old : { ...old, [key]: ev };
    });
  });
  const ready = copies.isSuccess || copies.isError;
  const postKey = (id: string | null) => ["post", site, service, creatorId, id, merged ? "all" : "one"];
  const fetchPost = (id: string): Promise<Post> => (merged ? api.mergedPost(r, id) : api.post(r, id));
  const post = useQuery({ queryKey: postKey(postId), queryFn: () => fetchPost(postId), enabled: ready });
  const [refreshing, setRefreshing] = useState(false);
  // The sites that have this post (only those are offered; none when just
  // one has it). One site's copy open: asked of the merged post, which
  // comes from what's stored.
  const postCopies = useQuery({
    queryKey: postKey(postId).slice(0, 5).concat("all"),
    queryFn: () => api.mergedPost(r, postId),
    enabled: ready && !merged && (copies.data?.length ?? 0) > 1,
    staleTime: 600_000,
  });
  const knownSources = opened?.sourcePicker;
  const freshSources = (merged ? (post.data as MergedPostDetail | undefined) : postCopies.data)?.copies ?? [];
  // An icon switch shares the known copies only for this post. A new anchor
  // can take time to load and may return only the copies it has cached.
  const carriedSources = knownSources?.service === service && knownSources.postId === postId
    && knownSources.copies.some((c) => c.site === site && c.creatorId === creatorId)
    ? knownSources.copies : [];
  const siteRow = [...new Map([...carriedSources, ...freshSources].map((c) => [c.site, c])).values()];
  const anchor = carriedSources.length && knownSources ? knownSources.anchor : { site, creatorId };
  const sourcePicker = { service, postId, copies: siteRow, anchor };
  // The creator's name while a post loads (same query as the creator page,
  // so it's usually cached already).
  const creatorInfo = useQuery({
    queryKey: ["creator", site, service, creatorId],
    queryFn: () => api.creator(r),
    staleTime: 600_000,
  });
  const states = useQuery({
    queryKey: ["postStates", site, service, creatorId, "single", postId],
    queryFn: () => api.postStates(r, [postId]),
  });
  const playbackFallback = useQuery({
    queryKey: ["versionPlaybackFallback", site, service, creatorId, postId, post.dataUpdatedAt, states.data?.[0]?.failed, states.data?.[0]?.state],
    queryFn: () => api.versionPlaybackFallback(r, postId),
    enabled: !!post.data,
  }).data;
  const local = useQuery({
    queryKey: ["localFiles", site, service, creatorId, postId],
    queryFn: () => api.localFiles(r, postId),
  });
  // Files of this post that are also in one of the creator's extracted
  // archives, and what this post's archives share with other posts.
  const archiveLinks = useQuery({
    queryKey: ["archiveLinks", site, service, creatorId, postId],
    queryFn: () => api.archiveLinks(r, postId),
  });
  const viewerQueue = useQuery({
    queryKey: ["postQueuedFiles", service, postId],
    queryFn: () => api.postQueuedFiles(service, postId),
    enabled: viewing != null,
  });
  const viewerRequest = useRef(false);
  const detailsRefreshTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const invalidateDetails = () =>
    qc.invalidateQueries({ queryKey: fileDetailsKey({ site, service, creatorId, postId }), exact: true });
  const queueDetailsRefresh = () => {
    // File details may read the download drive. Combine bursts of status events.
    if (detailsRefreshTimer.current != null) return;
    detailsRefreshTimer.current = setTimeout(() => {
      detailsRefreshTimer.current = null;
      void invalidateDetails();
    }, 300);
  };
  useEffect(() => () => {
    if (detailsRefreshTimer.current != null) clearTimeout(detailsRefreshTimer.current);
    detailsRefreshTimer.current = null;
  }, [site, service, creatorId, postId]);
  useTauriEvent("downloads-changed", () => {
    if (viewing != null) void viewerQueue.refetch();
    queueDetailsRefresh();
  });
  // Pick up files as soon as their downloads finish.
  useTauriEvent("download-status", () => {
    if (viewing != null) void viewerQueue.refetch();
    local.refetch();
    states.refetch();
    archiveLinks.refetch();
    queueDetailsRefresh();
  });
  // After a file was deleted or allowed again: its file, the post's skip
  // list and download state all change.
  const refreshFiles = () => {
    void invalidateDetails();
    local.refetch();
    states.refetch();
    archiveLinks.refetch();
    post.refetch();
  };
  const restore = async (url: string, name: string) => {
    try {
      await api.undeleteFile(site, service, creatorId, postId, url);
      notify(`${name} can be downloaded again`);
      refreshFiles();
    } catch (e) {
      notify(String(e), "err");
    }
  };
  const dl = useMutation({
    mutationFn: (extract: boolean) => (merged ? api.downloadMergedPost(r, postId, extract) : api.downloadPost(r, postId, extract)),
    onSuccess: (n) => {
      notify(n > 0 ? `Queued ${n} file${n === 1 ? "" : "s"}` : "Nothing to download: everything is on disk or already in the queue");
      states.refetch();
    },
    onError: (e) => notify(String(e), "err"),
  });

  const downloadSelection = useMutation({
    mutationFn: (urls: string[]) => api.downloadPostSelection(r, postId, merged, urls),
    onSuccess: (n, urls) => {
      notify(n > 0 ? `Queued ${n} file${n === 1 ? "" : "s"}` : "No selected files needed queueing");
      setSelected((old) => new Set([...old].filter((url) => !urls.includes(url))));
      void states.refetch();
    },
    onError: (e) => notify(String(e), "err"),
  });
  const downloadArchive = useMutation({
    mutationFn: (url: string) => api.downloadPostSelection(r, postId, merged, [url], true),
    onSuccess: (n) => {
      notify(n > 0 ? "Downloading the archive, then extracting into a new folder" : "Archive already requested or unavailable");
      void states.refetch();
    },
    onError: (e) => notify(String(e), "err"),
  });
  const p = post.data;
  const description = useMemo(() => {
    if (!p) return null;
    const combined = merged ? p as MergedPostDetail : undefined;
    const source = combined?.textFrom ?? site;
    const cid = combined?.copies.find((c) => c.site === source)?.creatorId ?? creatorId;
    return selectPostDescription({ site: source, creatorId: cid, html: p.html, text: p.text },
      combined?.descriptionAlternatives ?? [], (id) => sites?.find((s) => s.id === id)?.baseUrl ?? "", postVideos);
  }, [p, merged, site, creatorId, sites, postVideos]);
  // Gofile links without a Premium token: downloaded in Gofile's own window,
  // from each copy of the post that has them, with what was saved so far.
  const gofileCopies = useMemo<[SiteId, string][]>(() => (merged && copies.data?.length
    ? copies.data.map(([s, id]) => [s, id] as [SiteId, string])
    : [[site, creatorId]]), [merged, copies.data, site, creatorId]);
  const gofileLinkQueries = useQueries({
    queries: gofileCopies.map(([s, id]) => ({
      queryKey: ["gofileLinks", s, service, id, postId],
      queryFn: () => api.gofilePostLinks(s, service, id, postId),
      enabled: !!p,
      staleTime: 60_000,
    })),
  });
  const gofileLinks = useMemo(() => {
    const found = new Map<string, { url: string; site: SiteId; creatorId: string; caught: number }>();
    gofileLinkQueries.forEach((q, i) => {
      for (const link of q.data ?? []) {
        const old = found.get(link.url);
        if (!old) found.set(link.url, { ...link, site: gofileCopies[i][0], creatorId: gofileCopies[i][1] });
        else old.caught = Math.max(old.caught, link.caught);
      }
    });
    return [...found.values()];
  }, [gofileCopies, gofileLinkQueries]);
  const gofilePremium = useQuery({
    queryKey: ["hostAccounts", "gofile"],
    queryFn: async () => (await api.hostAccounts("gofile")).some((account) => !!account.username),
    enabled: gofileLinks.length > 0,
    staleTime: 30 * 60_000,
  });
  const gofileWindow = gofileLinks.length > 0 && gofilePremium.data === false;
  const gofileCaught = gofileLinks.reduce((n, link) => n + link.caught, 0);
  // The first link nothing was saved from yet is the one to open next.
  const gofileNext = gofileLinks.find((link) => link.caught === 0);
  const gofileQc = useQueryClient();
  useTauriEvent<{ phase: string; name?: string }>("gofile-window", (ev) => {
    if (ev.phase === "saved") {
      notify(`Saved ${ev.name ?? "the file"} from Gofile`);
      void gofileQc.invalidateQueries({ queryKey: ["post", site, service, creatorId] });
      void gofileQc.invalidateQueries({ queryKey: ["localFiles", site, service, creatorId, postId] });
      void gofileQc.invalidateQueries({ queryKey: ["gofileLinks"] });
    } else if (ev.phase === "failed") {
      notify("A Gofile download didn’t finish", "err");
    }
  });
  const st = states.data?.[0];
  // Match by URL, or by content hash when the site's URLs changed since.
  const localByUrl = useMemo(() => {
    // Full quality first; a lower-quality stand-in only where the original is missing.
    const all = local.data ?? [];
    const full = all.filter((l) => !l.quality);
    const byHash = new Map(full.filter((l) => l.sha256).map((l) => [l.sha256!.toLowerCase(), l]));
    const m = new Map(full.map((l) => [l.url, l]));
    // Files downloaded through another site have that site's URLs: match
    // them by hash, else by name and size.
    const byNameSize = new Map(full.filter((l) => l.size).map((l) => [`${l.name.toLowerCase()}|${l.size}`, l]));
    for (const f of post.data?.files ?? []) {
      const h = f.sha256?.toLowerCase();
      const direct = m.get(f.url);
      if (direct && (!h || !direct.sha256 || direct.sha256.toLowerCase() === h)) continue;
      m.delete(f.url);
      // Once a source gives a SHA-256, a same-name file on another
      // mirror must match it, even if its byte count happens to match.
      const hit = h ? byHash.get(h) : f.size ? byNameSize.get(`${f.name.toLowerCase()}|${f.size}`) : undefined;
      if (hit) m.set(f.url, hit);
    }
    // Another version of a file (file rules' twins) downloaded because the
    // kept one failed shows on its own tile, not in the kept one's place.
    const versionUrls = new Set((post.data?.versions ?? []).flatMap((v) => [v.url, v.twin]));
    for (const l of all.filter((l) => l.quality && l.originalUrl)) {
      if (versionUrls.has(l.url)) m.set(l.url, l);
      else if (!m.has(l.originalUrl!)) m.set(l.originalUrl!, l);
    }
    return m;
  }, [local.data, post.data?.files, post.data?.versions]);
  const skipped = useMemo(() => new Map((p?.skipped ?? []).map((x) => [x.url, x.reason])), [p]);
  const twins = useMemo(() => new Map((p?.skipped ?? []).filter((x) => x.twin).map((x) => [x.url, x.twin!])), [p]);
  const deletedFiles = (p?.skipped ?? []).filter((x) => x.reason === DELETED).length;
  const postBlocked = (p?.skipped ?? []).some((x) => x.reason === BLOCKED_POST);
  // One entry per file (copies from several sources merged), wanted files
  // first by name, then the skipped ones (their own row).
  const grouped = useMemo(() => {
    const files = p?.files ?? [];
    // A post-wide preview marker describes the site's own attachments,
    // not files the creator links to on MEGA or other external hosts.
    return groupFiles(
      p?.preview ? files.map((f) => f.previewOnly || externalHost(f.url) ? f : { ...f, previewOnly: true }) : files,
      localByUrl, skipped, twins,
    );
  }, [p?.files, p?.preview, localByUrl, skipped, twins]);
  // The grid's aggregate state can come from another mirror of the post.
  // On one source's page, don't let that block a missing known original.
  const needsOriginal = !merged && st?.state === "complete" && local.isSuccess && grouped.wanted.some(
    (g) => (!g.local || !!g.local.quality) && g.sources.some((f) => f.sha256 && !skipped.has(f.url)),
  );
  // The stored post state can describe a different mirror or a skipped
  // fallback. Do not label a wanted original as low quality on that basis.
  const listedOriginalsSaved = st?.state === "lowq" && local.isSuccess && grouped.wanted.length > 0
    && grouped.wanted.every(({ local: saved, sources }) => saved && !saved.quality && !saved.unreachable
      && sources.some((f) => !f.previewOnly && !skipped.has(f.url)
        && (f.sha256 ? f.sha256.toLowerCase() === saved.sha256?.toLowerCase() : f.url === saved.url)));
  const downloaded = st?.state === "complete" && !needsOriginal;
  const hasExtractableArchives = grouped.wanted.some((g) =>
    !g.multipart && !g.local && g.sources.some((f) => !skipped.has(f.url) && canDownloadAndExtract(f)));
  // Versions of a file (file rules' twin and pair lines): one tile each,
  // the kept version showing, unless shown apart.
  const [versionsTogether, setVersionsTogether] = usePersistent("postVersionsTogether", true);
  const [showingOther, setShowingOther] = useState<Set<string>>(new Set());
  const hasVersions = (p?.versions?.length ?? 0) > 0;
  const { wanted, skippedGroups, paired } = useMemo(
    () =>
      versionsTogether && hasVersions
        ? pairVersions(grouped.wanted, grouped.skippedGroups, p?.versions ?? [], showingOther)
        : { ...grouped, paired: 0 },
    [grouped, versionsTogether, hasVersions, p?.versions, showingOther],
  );
  const flipVersion = (t: VersionTile) =>
    setShowingOther((s) => {
      const n = new Set(s);
      if (n.has(t.main.file.url)) n.delete(t.main.file.url);
      else n.add(t.main.file.url);
      return n;
    });
  const versionSwitch = (g: FileGroup) => {
    const t = g.version;
    if (!t) return null;
    const pick = (other: boolean) => (e: React.MouseEvent) => {
      e.stopPropagation();
      e.preventDefault();
      if (other === t.showingOther) return;
      // The other version's video starts where this one was.
      const tile = (e.currentTarget as HTMLElement).closest("[data-version]");
      const v = tile?.querySelector<HTMLVideoElement>("video:not(.kept-version)");
      flipVersion(t);
      if (v) carryTime(t.main.file.url, v.currentTime, v.paused);
    };
    return (
      <span className="version-switch" onClick={(e) => e.stopPropagation()} title="Two versions of this file (your file rules paired them): switch which one shows">
        <span role="button" className={t.showingOther ? "" : "on"} onClick={pick(false)}>
          {t.mainLabel}
          {t.main.skipReason ? " · skipped" : ""}
        </span>
        <span role="button" className={t.showingOther ? "on" : ""} onClick={pick(true)}>
          {t.otherLabel}
          {t.other.skipReason ? " · skipped" : ""}
        </span>
      </span>
    );
  };
  const ordered = [...wanted, ...skippedGroups];
  // Skipped files (even if already on disk): Prev/Next in the viewer pass
  // over them; clicking one still opens it.
  // Unextracted archives and other unsupported files are passed over.
  const items: ViewerItem[] = ordered.map((g) => {
    const it = { ...viewerItem(g), details: { post: { site, service, creatorId, postId }, file: g } };
    return g.version
      ? {
          ...it,
          // The other version is a key press away: not passed over.
          skipped: !canView(g),
          version: { labels: [g.version.mainLabel, g.version.otherLabel], showingOther: g.version.showingOther },
        }
      : it;
  });
  function viewerItem(g: FileGroup): ViewerItem {
    const { file: f, local: l, skipReason } = g;
    const skip = !!skipReason || !canView(g);
    if (l && extractedFolder(g)) {
      return { src: localSrc(l.id), name: l.name, kind: "archive", localId: l.id, archiveFolder: l.id, skipped: skip };
    }
    return l && l.unreachable
      ? { src: f.url, name: f.name, kind: viewKind(f.kind, f.name), thumbhash: f.thumbhash, skipped: skip, inHydrus: true, hydrusOnly: true, unreachable: true }
      : l
      ? { src: localSrc(l.id), name: l.quality ? l.name : f.name, kind: viewKind(f.kind, f.name), thumbhash: f.thumbhash, localId: l.id, dest: l.dest, quality: l.quality, skipped: skip, inHydrus: l.inHydrus, hydrusOnly: l.hydrusOnly }
      : { src: f.url, name: f.name, kind: viewKind(f.kind, f.name), thumbhash: f.thumbhash, skipped: skip, alternates: f.alternates, origin: { site, service, creatorId, postId, sha256: f.sha256 } };
  }
  // A file tile: pictures, videos and audio open in the viewer; anything
  // else (archives, documents) opens with its own app once downloaded.
  const openTile = (g: FileGroup, i: number) => {
    if (g.multipart) {
      if (g.multipart.downloaded === g.multipart.total) document.getElementById("post-archives")?.scrollIntoView({ behavior: "smooth", block: "center" });
      else notify("Download all parts before extracting this archive.");
      return;
    }
    if (needsDownload(g)) {
      notify(g.skipReason ? "This file isn't available to view." : "Download this file first. Right-click for download options.");
      return;
    }
    if (inViewer(g.file)) return setViewing(i);
    if (g.local) {
      api.openLocalFile(g.local.id).catch((e) => notify(String(e), "err"));
    } else if (externalHost(g.file.url)) {
      void openUrl(g.file.url);
    } else {
      notify(`${g.file.name} isn't downloaded yet; it opens with its own app once it is`);
    }
  };
  const canQueue = (g: FileGroup) => missingGroupUrls(g).length > 0;
  const viewerQueued = (f: MediaFile) => viewerQueue.data?.some(([url, sha]) =>
    url === f.url || (!!f.sha256 && f.sha256.toLowerCase() === sha?.toLowerCase()),
  );
  const downloadViewerFile = async (i: number) => {
    const g = ordered[i];
    if (!g || !canQueue(g) || !canView(g) || !viewerQueue.isSuccess || viewerQueued(g.file)
      || downloadSelection.isPending || viewerRequest.current) return;
    viewerRequest.current = true;
    try {
      await downloadSelection.mutateAsync([g.file.url]);
      await Promise.all([viewerQueue.refetch(), local.refetch()]);
    } catch {
      // downloadSelection reports the error.
    } finally {
      viewerRequest.current = false;
    }
  };
  const onTileClick = (e: MouseEvent, g: FileGroup, i: number) => {
    if (e.ctrlKey || e.metaKey || e.shiftKey) {
      if (!canQueue(g)) return;
      const url = g.file.url;
      const anchor = ordered.findIndex((entry) => entry.file.url === selectionAnchor.current);
      if (e.shiftKey && anchor >= 0) {
        const range = ordered.slice(Math.min(anchor, i), Math.max(anchor, i) + 1).filter(canQueue);
        setSelected((old) => new Set([...(e.ctrlKey || e.metaKey ? old : []), ...range.map((f) => f.file.url)]));
      } else {
        selectionAnchor.current = url;
        setSelected((old) => {
          const next = new Set(old);
          if (next.has(url)) next.delete(url);
          else next.add(url);
          return next;
        });
      }
      return;
    }
    setSelected(new Set());
    selectionAnchor.current = null;
    openTile(g, i);
  };
  const onTileMenu = (e: MouseEvent, g: FileGroup) => {
    if (g.local?.hydrusOnly || g.skipReason === BLOCKED_POST) return;
    e.preventDefault();
    const url = g.file.url;
    const inSelection = selected.has(url);
    const downloadUrls = !canQueue(g) ? [] : inSelection
      ? ordered.filter((entry) => canQueue(entry) && selected.has(entry.file.url)).flatMap(missingGroupUrls)
      : missingGroupUrls(g);
    if (!inSelection) {
      setSelected(new Set());
      selectionAnchor.current = null;
    }
    setFileMenu({
      x: e.clientX,
      y: e.clientY,
      files: g.multipart ? g.multipart.parts.flatMap((part) => part.sources) : g.sources,
      multipart: g.multipart ? g.file.name : undefined,
      blocked: !g.local && isDeleted(g),
      localId: g.local?.id,
      localPath: g.local?.dest,
      sha256: g.local?.sha256,
      downloadUrls,
    });
  };
  const viewable = items.map((it, i) => (it.skipped ? -1 : i)).filter((i) => i >= 0);
  // What can show a file's picture without a thumbnail: the downloaded
  // copy, or a source the host serves directly (the site, catbox; not MEGA
  // or Google Drive, whose links are pages or encrypted).
  const previewSrc = (g: FileGroup): string | null => {
    if (g.local && !g.local.unreachable) return localSrc(g.local.id);
    const direct = g.sources.find((f) => !externalHost(f.url) || externalHost(f.url) === "catbox");
    return direct?.url ?? null;
  };
  // The source with a thumbnail on the site, if any.
  const thumbFile = (g: FileGroup) => g.sources.find((f) => f.thumbUrl) ?? g.file;
  const isDeleted = (g: FileGroup) => g.skipReason === DELETED || g.skipReason === BLOCKED_FILE;
  const isBlocked = (g: FileGroup) => g.skipReason === BLOCKED_FILE || g.skipReason === BLOCKED_POST;
  const skipBadge = (g: FileGroup) =>
    g.skipReason && !g.local ? (
      <span className="badge skip-badge local-badge" title={g.skipReason}>
        {isBlocked(g) ? "Blocked" : isDeleted(g) ? "Deleted" : "Skipped"}
      </span>
    ) : null;
  // Sources in the pill: the site first, then file hosts in the post's own
  // order (the order the post lists or links them).
  const pillOrder = (g: FileGroup) => {
    const pos = (f: MediaFile) => p?.files.indexOf(f) ?? 0;
    const byPost = [...g.sources].sort((a, b) => pos(a) - pos(b));
    return [...byPost.filter((f) => !externalHost(f.url)), ...byPost.filter((f) => externalHost(f.url))];
  };
  // Where the file comes from: a Merged pill with every source's icon, or
  // the file host's badge.
  const sourceBadge = (g: FileGroup) =>
    g.multipart ? (
      <span className="badge accent host-badge" title="Downloaded volumes / known parts">{g.multipart.downloaded}/{g.multipart.total} parts</span>
    ) : g.sources.length > 1 ? (
      <span
        className="badge merged-badge host-badge"
        title={`The same file from ${g.sources.length} sources (matched by size and hash):\n${pillOrder(g)
          .map((f) => `${externalHost(f.url) ?? SITE_LABELS[site]}: ${f.name}`)
          .join("\n")}`}
      >
        <span className="host-label">Merged</span>
        {pillOrder(g).map((f) => (
          <SourceIcon key={f.url} site={site} url={f.url} />
        ))}
      </span>
    ) : externalHost(g.file.url) ? (
      <span className="badge accent host-badge" title={`Linked from the post, hosted on ${externalHost(g.file.url)}`}>
        <SourceIcon site={site} url={g.file.url} />
        <span className="host-label">{externalHost(g.file.url)}</span>
      </span>
    ) : null;
  // The file is also inside an archive the creator released (matched by
  // hash after extracting it); clicking goes to the archive's post.
  const archiveBadge = (g: FileGroup) => {
    const refs = g.local ? archiveLinks.data?.files[g.local.id] : undefined;
    if (!refs?.length) return null;
    const other = refs.find((a) => a.postId !== postId);
    return (
      <span
        className="badge archive-badge"
        title={`Also inside ${refs
          .map((a) => `${a.name}${a.postId === postId ? " (this post)" : ` in “${a.postTitle || a.postId}”`}`)
          .join(", ")}${other ? "\nClick to open that post" : ""}`}
        onClick={(e) => {
          if (!other) return;
          e.stopPropagation();
          nav(postLink(other.postId));
        }}
      >
        <ArchiveGlyph size={13} /> {other ? "in zip" : "in zip here"}
      </span>
    );
  };
  // A post of one to three wanted pictures or videos shows them large
  // instead of as a grid of small thumbnails.
  const featured = wanted.length > 0 && wanted.length <= 3 && wanted.every((g) => g.file.kind === "image" || g.file.kind === "video");
  // Mount raw sources only for visible previews with a slot under the video limit.
  const previewKey = (g: FileGroup, i: number, details = false) =>
    postVideos && viewing == null && !browsing && g.file.kind === "video" && !!previewSrc(g)
      && (details
        ? !!g.local && !g.local.unreachable && !g.local.hydrusOnly && !thumbFile(g).thumbUrl
        : !g.skipReason && ((g.local && !g.local.unreachable) || !thumbFile(g).thumbUrl))
      ? `${details ? "details:" : ""}${postId}:${i}:${g.file.url}` : undefined;
  const previewTargets = JSON.stringify(ordered.flatMap((g, i) => [
    previewKey(g, i), showDetails ? previewKey(g, i, true) : undefined,
  ]).filter(Boolean));
  useEffect(() => {
    const root = previewRoot.current;
    setVisibleVideos([]);
    if (!root || previewTargets === "[]") return;
    const observed = new Set<HTMLElement>();
    const visible = new Set<HTMLElement>();
    const update = () => setVisibleVideos(Array.from(visible, (el) => el.dataset.postVideo!));
    const observer = new IntersectionObserver((entries) => {
      for (const entry of entries) {
        const el = entry.target as HTMLElement;
        if (!observed.has(el)) continue;
        if (entry.isIntersecting && entry.intersectionRatio >= 0.25) visible.add(el);
        else visible.delete(el);
      }
      update();
    }, { threshold: 0.25 });
    const collect = () => {
      const tiles = new Set(root.querySelectorAll<HTMLElement>("[data-post-video]"));
      let removed = false;
      for (const el of observed) {
        if (tiles.has(el)) continue;
        removed = visible.delete(el) || removed;
        observer.unobserve(el);
        observed.delete(el);
      }
      for (const el of tiles) {
        if (observed.has(el)) continue;
        observed.add(el);
        observer.observe(el);
      }
      if (removed) update();
    };
    // Featured rows mount after their width is measured and can move tiles
    // between rows on resize. Observe those tiles when they actually mount.
    const mounts = new MutationObserver(collect);
    mounts.observe(root, { childList: true, subtree: true });
    collect();
    return () => {
      mounts.disconnect();
      observer.disconnect();
      observed.clear();
    };
  }, [previewTargets, featured]);
  const activeVideos = new Set(videoLimit > 0 ? visibleVideos.slice(0, videoLimit) : visibleVideos);
  const loadPreviewVideo = (g: FileGroup, i: number) => activeVideos.has(previewKey(g, i) ?? "");
  const postLink = (id: string) => appPostPath(site, service, creatorId, id);
  // Newer/older posts: from the list the creator page showed (its search
  // and filters) when it passed one, else the site's own order.
  const postNav = opened?.postNav;
  // Opened from a merged (all sites) list: which site a file came
  // through doesn't matter there.
  const showVia = !merged && !(location.state as { merged?: boolean } | null)?.merged;
  const listIdx = postNav?.ids ? postNav.ids.indexOf(postId) : -1;
  const inList = listIdx >= 0;
  const newerId = inList ? (postNav!.ids![listIdx - 1] ?? null) : (p?.prevId ?? null);
  const olderId = inList ? (postNav!.ids![listIdx + 1] ?? null) : (p?.nextId ?? null);
  // Moving between posts replaces this history entry, so Backspace still
  // goes straight back to the creator page. `view` opens the viewer on the
  // new post, at the end it was entered from.
  const goPost = (id: string, dir: "newer" | "older", view = false) => {
    travel = dir;
    nav(`${postLink(id)}?dir=${dir}${view ? "&view=1" : ""}`, { replace: true, state: { ...location.state, sourcePicker: undefined } });
  };
  // A new post starts with the viewer closed unless asked to open it
  // (declared first so the opening below wins).
  useEffect(() => setViewing(null), [postId]);
  const [sp, setSp] = useSearchParams();
  const dir = sp.get("dir") as "newer" | "older" | null;
  const openViewer = sp.get("view") === "1";
  useEffect(() => {
    if (!dir || !p || p.id !== postId) return;
    // Keep going past posts with nothing to view (in the viewer), and past
    // text-only posts when the creator page hides them.
    const skip = (openViewer && viewable.length === 0) || (!inList && !!postNav?.skipText && isTextOnly(p));
    const onward = dir === "newer" ? newerId : olderId;
    if (skip && onward) {
      goPost(onward, dir, openViewer);
      return;
    }
    if (openViewer && viewable.length) setViewing(dir === "newer" ? viewable[viewable.length - 1] : viewable[0]);
    setSp({}, { replace: true, state: location.state });
  }, [dir, openViewer, p, postId, viewable.length]);
  // ←/→ move between posts here too, as they do in the viewer.
  useEffect(() => {
    if (viewing != null) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || inTextField(e)) return;
      if (isKey(e, keys["post.newer"]) && newerId) goPost(newerId, "newer");
      else if (isKey(e, keys["post.older"]) && olderId) goPost(olderId, "older");
      else return;
      e.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });
  // Load the next few posts' text and file lists (not their files) ahead,
  // one at a time: three the way the user is moving, one the other way, so
  // moving on is instant even for posts not read before.
  const qc = useQueryClient();
  useEffect(() => {
    if (!p || p.id !== postId) return;
    let stop = false;
    const step = (id: string, d: "newer" | "older", q: Post): string | null => {
      if (inList) return postNav!.ids![postNav!.ids!.indexOf(id) + (d === "newer" ? -1 : 1)] ?? null;
      return (d === "newer" ? q.prevId : q.nextId) ?? null;
    };
    const walk = async (first: string | null, d: "newer" | "older", n: number) => {
      let id = first;
      for (let k = 0; k < n && id && !stop; k++) {
        const at = id;
        void qc.prefetchQuery({ queryKey: ["localFiles", site, service, creatorId, at], queryFn: () => api.localFiles(r, at), staleTime: 60_000 });
        try {
          const q = await qc.fetchQuery({ queryKey: postKey(at), queryFn: () => fetchPost(at), staleTime: PREFETCH_FRESH });
          id = step(at, d, q);
        } catch {
          return;
        }
      }
    };
    const back = travel === "older" ? "newer" : "older";
    void (async () => {
      await walk(travel === "older" ? olderId : newerId, travel, AHEAD);
      await walk(back === "older" ? olderId : newerId, back, 1);
    })();
    return () => {
      stop = true;
    };
  }, [p?.id, postId, newerId, olderId]);
  // In the viewer, the next post's first files are loaded ahead too.
  const aheadId = viewing != null ? olderId : null;
  const aheadPost = useQuery({
    queryKey: postKey(aheadId),
    queryFn: () => fetchPost(aheadId!),
    enabled: !!aheadId && ready,
    staleTime: PREFETCH_FRESH,
  });
  const aheadLocal = useQuery({
    queryKey: ["localFiles", site, service, creatorId, aheadId],
    queryFn: () => api.localFiles(r, aheadId!),
    enabled: !!aheadId,
    staleTime: 60_000,
  });
  const upcoming = useMemo((): ViewerItem[] => {
    const q = aheadPost.data;
    if (!q) return [];
    const locals = new Map((aheadLocal.data ?? []).filter((l) => !l.quality).map((l) => [l.url, l]));
    const skips = new Map((q.skipped ?? []).map((x) => [x.url, x.reason]));
    const twinsAhead = new Map((q.skipped ?? []).filter((x) => x.twin).map((x) => [x.url, x.twin!]));
    return groupFiles(q.files, locals, skips, twinsAhead)
      .wanted.filter(canView)
      .map((g): ViewerItem => (g.local ? { src: localSrc(g.local.id), name: g.file.name, kind: viewKind(g.file.kind, g.file.name), localId: g.local.id } : { src: g.file.url, name: g.file.name, kind: viewKind(g.file.kind, g.file.name) }));
  }, [aheadPost.data, aheadLocal.data]);

  const tile = (g: FileGroup, i: number) => {
    const f = g.file;
    // An extracted archive: its folder, opened with one click.
    const folder = extractedFolder(g);
    if (folder) {
      const deleted = g.local!.dest === folder;
      return (
        <button
          key={f.url}
          className="gallery-item extracted-folder"
          onClick={() => setBrowsing({ id: g.local!.id, name: f.name })}
          // Middle click: the folder in the file manager.
          onAuxClick={(e) => {
            if (e.button !== 1) return;
            e.preventDefault();
            api.openExtractedFolder(g.local!.id).catch((err) => notify(String(err), "err"));
          }}
          onMouseDown={(e) => e.button === 1 && e.preventDefault()}
          title={`Show the files it was extracted into (middle click: open the folder)\n${folder}`}
        >
          <div className="thumb">
            <span className="file-icon file-glyph archive">
              <FolderGlyph size={60} />
              <span className="file-ext">{deleted ? "EXTRACTED" : "EXTRACTED · ARCHIVE KEPT"}</span>
            </span>
          </div>
          {sourceBadge(g)}
          {localBadge(g.local!, showVia)}
          <div className="gallery-caption">
            <span className="ellipsis" title={f.name}>
              {f.name}
            </span>
            <span className="muted small">Show files</span>
          </div>
        </button>
      );
    }
    return (
      <button
        key={g.version?.main.file.url ?? f.url}
        data-version={g.version?.main.file.url}
        data-post-video={previewKey(g, i)}
        className={`gallery-item kind-${f.kind}${g.skipReason ? " skipped" : ""}${needsDownload(g) ? " download-first" : ""}`}
        aria-pressed={canQueue(g) ? selected.has(f.url) : undefined}
        onClick={(e) => onTileClick(e, g, i)}
        onContextMenu={(e) => onTileMenu(e, g)}
        title={g.skipReason ?? (needsDownload(g) ? "Download first · Right-click for options" : undefined)}
      >
        <FileThumb
          f={thumbFile(g)}
          src={previewSrc(g)}
          play={!!g.local && !g.local.unreachable}
          showVideos={postVideos}
          loadVideo={loadPreviewVideo(g, i)}
          still={g.local?.hydrusOnly && !g.local.unreachable ? thumbSrc(g.local.id) : null}
        />
        {sourceBadge(g)}
        {archiveBadge(g)}
        {g.local &&
          (g.local.quality ? (
            <span className="badge warn local-badge" title="Only a lower-quality version could be downloaded">
              LQ {g.local.quality}
            </span>
          ) : (
            localBadge(g.local, showVia)
          ))}
        {skipBadge(g)}
        {versionSwitch(g)}
        <div className="gallery-caption">
          <span className="ellipsis" title={f.name}>
            {f.name}
          </span>
          {isDeleted(g) && !g.local && !g.multipart && (
            <span
              role="button"
              className="restore-link small"
              title="Let post and bulk downloads fetch this file again"
              onClick={(e) => {
                e.stopPropagation();
                void restore(f.url, f.name);
              }}
            >
              Allow download again
            </span>
          )}
          {needsDownload(g) && !g.skipReason && <span className="muted small">Download first</span>}
          <span className="muted small">
            {[formatDuration(f.durationMs), f.size ? formatBytes(f.size) : null, f.width && `${f.width}×${f.height}`]
              .filter(Boolean)
              .join(" · ")}
          </span>
        </div>
      </button>
    );
  };

  return (
    <div className="page post-page" ref={previewRoot}>
      <div className="crumbs">
        <Link
          to={creatorPath}
          onClick={(e) => {
            if (e.ctrlKey || e.metaKey || e.shiftKey) return;
            e.preventDefault();
            goUp(creatorPath, (from) => from.split("?")[0] === creatorPath);
          }}
        >
          ← {p?.creatorName ?? (creatorInfo.data?.displayName || creatorInfo.data?.name || creatorId)}
        </Link>
        <PostSites
          copies={siteRow}
          current={site}
          merged={merged}
          textFrom={merged && p ? (p as MergedPostDetail).textFrom : undefined}
          onAll={() => nav(appPostPath(anchor.site, service, anchor.creatorId, postId), { replace: true, state: { ...(location.state as object | null), only: false, postNav: { ...postNav, only: false }, sourcePicker } })}
          onSite={(c) =>
            nav(appPostPath(c.site, service, c.creatorId, postId), {
              replace: true,
              // That site's own neighbours, not the merged list's.
              state: { ...(location.state as object | null), only: true, postNav: undefined, sourcePicker },
            })
          }
        />
        <span className="grow" />
        <div className="row gap">
          {/* The API's "prev" is the newer post. */}
          <button className="btn ghost" disabled={!newerId} onClick={() => newerId && goPost(newerId, "newer")}>
            ‹ Newer
          </button>
          <button className="btn ghost" disabled={!olderId} onClick={() => olderId && goPost(olderId, "older")}>
            Older ›
          </button>
          <button
            className="btn ghost"
            disabled={refreshing || !p}
            title={merged ? "Read this post again from every site that has it" : "Read this post again from the site"}
            onClick={async () => {
              setRefreshing(true);
              setLinkLookups({});
              try {
                const fresh = merged ? await api.mergedPost(r, postId, true) : await api.post(r, postId, true);
                qc.setQueryData(postKey(postId), fresh);
                void local.refetch();
                void states.refetch();
              } catch (e) {
                notify(String(e), "err");
              } finally {
                setRefreshing(false);
              }
            }}
          >
            {refreshing ? <span className="spinner" /> : "↻"} Refresh
          </button>
        </div>
      </div>
      <LinkLookupStatus links={Object.values(linkLookups).filter((link) =>
        !(gofileWindow && link.host === "Gofile" && link.phase === "failed"))} />
      {gofileWindow && (
        <section className="card stack" aria-label="Gofile downloads">
          <div className="row gap wrap small">
            <span>
              Gofile without a Premium token: open a link and click Download on each file in Gofile’s window.
              Each one is saved to this post as it finishes; the window stays open for the next.
              {gofileCaught > 0 && <> <strong>{gofileCaught} saved so far.</strong></>}
            </span>
          </div>
          <div className="row gap wrap small">
            {gofileLinks.map((link, i) => (
              <button className={`btn small${link.caught === 0 && link.url === gofileNext?.url ? " primary" : ""}`}
                key={link.url} type="button" title={link.url}
                onClick={() => void api.openGofileWindow(link.site, service, link.creatorId, postId, link.url)
                  .catch((e) => notify(String(e), "err"))}>
                {gofileLinks.length > 1 ? `Link ${i + 1}` : "Open in Gofile"}
                {link.caught > 0 ? ` · ✓ ${link.caught} saved` : ""}
              </button>
            ))}
          </div>
        </section>
      )}
      {post.isLoading && <div className="muted pad"><span className="spinner" /> Loading…</div>}
      {post.isError && <div className="error">{String(post.error)}</div>}
      {p && (
        <>
          <header className="page-head">
            <h1>
              {isDm(p.id) && <span className="badge accent dm-badge">DM</span>}
              {postDisplayTitle(p)}
            </h1>
            <div className="muted">
              {formatDate(p.published)}
              {!!p.edited && <> · Updated on {SITE_LABELS[(p as Partial<MergedPostDetail>).textFrom ?? p.site]}: {formatDateTime(p.edited)}</>}
              {" "}· {ordered.length} file{ordered.length === 1 ? "" : "s"}
              {paired > 0 && ` (+${paired} other version${paired === 1 ? "" : "s"})`}
              {skippedGroups.length > 0 && (
                <span title={skippedGroups.map((g) => `${g.file.name}: ${g.skipReason}`).join("\n")}>
                  {" "}
                  ({skippedGroups.length} skipped)
                </span>
              )}
              {st && (
                <>
                  {" "}·{" "}
                  {needsOriginal ? (
                    <span className="warn-text">originals from this source aren't saved</span>
                  ) : st.state === "complete" ? (
                    <span className="ok">all files downloaded{st.via && showVia ? ` from ${SITE_LABELS[st.via]}` : ""}</span>
                  ) : listedOriginalsSaved ? (
                    <span className="ok">all listed files downloaded</span>
                  ) : st.state === "lowq" ? (
                    <span className="warn-text">
                      all files saved, {st.lowq} only in lower quality (the original couldn't be downloaded)
                    </span>
                  ) : (
                    <span className={st.done ? "warn-text" : ""}>
                      {st.done}/{st.total} downloaded{st.via && showVia ? ` from ${SITE_LABELS[st.via]}` : ""}{st.queued ? ` · ${st.queued} in the queue` : ""}
                      {st.failed ? ` · ${st.failed} failed` : ""}
                    </span>
                  )}
                </>
              )}
            </div>
            {p.tags.length > 0 && (
              <div className="tags post-source-tags" role="group" aria-label="Source tags">
                {p.tags.map((t) => (
                  <Link
                    key={t}
                    className="badge tag-link"
                    title={`${p.creatorName ?? "This creator"}'s posts tagged “${t}”`}
                    to={`${appCreatorPath(site, service, creatorId)}?tag=${encodeURIComponent(t)}`}
                  >
                    #{t}
                  </Link>
                ))}
              </div>
            )}
            {playbackFallback && (
              <p className="muted">
                The original isn’t available in full.{" "}
                <Link to={appPostPath(playbackFallback.site, playbackFallback.service, playbackFallback.creatorId, playbackFallback.postId)}>
                  Open lower version: {playbackFallback.title}
                </Link>
              </p>
            )}
            <div className="row gap wrap">
              <button
                className={`btn ${downloaded ? "" : "primary"}`}
                onClick={() => dl.mutate(extractArchives && hasExtractableArchives)}
                disabled={dl.isPending || !p.files.length || downloaded}
              >
                {downloaded
                  ? "✓ Downloaded"
                  : needsOriginal || (st?.state === "lowq" && !listedOriginalsSaved)
                    ? "⤓ Try the original quality again"
                    : st?.state === "partial"
                    ? `⤓ Download the ${st.total - st.done} missing file${st.total - st.done === 1 ? "" : "s"}`
                    : "⤓ Download post"}
              </button>
              {!downloaded && hasExtractableArchives && (
                <label className="row gap small" title="Applies to newly queued standalone ZIP, 7z and RAR archives.">
                  <input
                    type="checkbox"
                    checked={extractArchives}
                    disabled={dl.isPending}
                    onChange={(e) => setExtractArchives(e.target.checked)}
                  />
                  Extract archives after download
                </label>
              )}
              <button
                className="btn ghost"
                onClick={() => openUrl(siteUrl(info, postPath(site, service, creatorId, postId)))}
              >
                Open on site ↗
              </button>
              <PageCopyButtons links={pageLinks} preferSite={settings.data?.copySiteLinks ?? false}
                shortcut={showBinding(keys["app.copyPage"])} alternativeShortcut={showBinding(keys["app.copyOtherPage"])} />
              {local.data && local.data.length > 0 && (
                <button className="btn ghost" title={local.data[0].dest} onClick={() => api.openLocalFolder(local.data![0].id)}>
                  Open folder
                </button>
              )}
              {local.data && local.data.length > 0 && (
                <button
                  className="btn ghost danger"
                  title="Deletes this post's downloaded files and its folder. The post stays in the app."
                  onClick={async () => {
                    try {
                      if (await deletePostFiles(p, postDisplayTitle(p))) {
                        refreshFiles();
                        refreshLibrary(qc);
                      }
                    } catch (e) {
                      notify(String(e), "err");
                    }
                  }}
                >
                  Delete downloaded files
                </button>
              )}
              {deletedFiles > 0 && (
                <button
                  className="btn ghost"
                  title="Files you deleted aren't downloaded again. This lets Download fetch them again."
                  onClick={async () => {
                    try {
                      const n = await api.undeletePost(r, postId);
                      notify(`${n} deleted file${n === 1 ? "" : "s"} can be downloaded again`);
                      refreshFiles();
                      refreshLibrary(qc);
                    } catch (e) {
                      notify(String(e), "err");
                    }
                  }}
                >
                  Allow deleted files again ({deletedFiles})
                </button>
              )}
              {postBlocked ? (
                <button
                  className="btn ghost"
                  title="This post is blocked on every mirror site. This lets it download again."
                  onClick={async () => {
                    try {
                      await api.unblockPost(service, postId);
                      notify("The post can be downloaded again");
                      refreshFiles();
                    } catch (e) {
                      notify(String(e), "err");
                    }
                  }}
                >
                  Allow this post again
                </button>
              ) : (
                <button
                  className="btn ghost danger"
                  title="Never download this post, on any mirror site (the Blacklist page lists it)"
                  onClick={async () => {
                    try {
                      if (await blockPost(p, postDisplayTitle(p))) refreshFiles();
                    } catch (e) {
                      notify(String(e), "err");
                    }
                  }}
                >
                  Never download
                </button>
              )}
              {p.files.length > 0 && (
                <button
                  className={`btn ghost${showDetails ? " on" : ""}`}
                  onClick={() => setShowDetails(!showDetails)}
                  title="Hashes, sizes, dates, paths and download records of every file (I in the viewer)"
                >
                  {showDetails ? "Hide file details" : "File details"}
                </button>
              )}
              <PostHydrusPicker site={site} service={service} creatorId={creatorId} postId={postId} />
              {!isDm(p.id) && wanted.length > 0 && <ShareDrag key={p.id} items={wanted.map((g) => ({
                id: g.local?.hydrusOnly || g.local?.unreachable ? null : g.local?.id,
                size: g.local?.size,
                url: g.file.url,
              }))} />}
            </div>
          </header>

          {(p.preview || p.files.some((f) => f.previewOnly)) && (
            <div className="preview-only-bar small">
              <b>{grouped.wanted.some((g) => g.sources.some((f) => !f.previewOnly)) ? "Includes preview attachments." : "Previews only."}</b>{" "}
              {p.preview?.sameAs
                ? `These match the previews on ${SITE_LABELS[p.preview.sameAs]}.`
                : "These attachments are marked as previews or match known preview files."}{" "}
              Full attachments and supported linked files are tried first. Previews do not count as originals.
            </div>
          )}

          {hasVersions && (
            <div className="versions-bar small">
              <span className="muted">
                {versionsTogether
                  ? `${paired} file${paired === 1 ? " has" : "s have"} another version (your file rules paired them): one tile each, the kept version showing. Switch versions on the tile.`
                  : "Versions your file rules paired are shown as separate files."}
              </span>
              <div className="segmented" role="group" title="How versions of a file show on post pages">
                <button className={versionsTogether ? "on" : ""} onClick={() => setVersionsTogether(true)}>
                  Versions together
                </button>
                <button className={versionsTogether ? "" : "on"} onClick={() => setVersionsTogether(false)}>
                  Apart
                </button>
              </div>
            </div>
          )}

          {featured && (
            <JustifiedRows
              ratios={wanted.map((g, i) => learnedRatio[`${postId}:${i}`] ?? fileRatio(thumbFile(g)))}
              render={(i, width) => {
                const g = wanted[i];
                return (
                  <button
                    key={g.version?.main.file.url ?? g.file.url}
                    data-version={g.version?.main.file.url}
                    data-post-video={previewKey(g, i)}
                    className={`feature-item kind-${g.file.kind}${g.skipReason ? " skipped" : ""}${needsDownload(g) ? " download-first" : ""}`}
                    aria-pressed={canQueue(g) ? selected.has(g.file.url) : undefined}
                    onClick={(e) => onTileClick(e, g, i)}
                    onContextMenu={(e) => onTileMenu(e, g)}
                    title={needsDownload(g) ? `${g.file.name} · Download first · Right-click for options` : g.file.name}
                  >
                    <FeaturedFile
                      f={thumbFile(g)}
                      src={previewSrc(g)}
                      play={!!g.local && !g.local.unreachable}
                      showVideos={postVideos}
                      loadVideo={loadPreviewVideo(g, i)}
                      frameWidth={wanted.length > 1 ? width : undefined}
                      onRatio={(r) => setLearnedRatio((m) => ({ ...m, [`${postId}:${i}`]: r }))}
                    >
                      {sourceBadge(g)}
                      {needsDownload(g) && <span className="badge local-badge">Download first</span>}
                      {archiveBadge(g)}
                      {g.local && localBadge(g.local, showVia)}
                      {versionSwitch(g)}
                    </FeaturedFile>
                  </button>
                );
              }}
            />
          )}

          {wanted.length > 0 && !featured && (
            <div className="gallery">{wanted.map((g, i) => tile(g, i))}</div>
          )}
          {fileMenu && (
            <FileBlockMenu
              at={fileMenu}
              post={{ site, service, creatorId, id: postId }}
              onClose={() => setFileMenu(null)}
              onChanged={() => {
                refreshFiles();
                refreshLibrary(qc);
              }}
              onAllow={(url, name) => void restore(url, name)}
              onDownload={(urls) => downloadSelection.mutate(urls)}
              onDownloadAndExtract={downloadArchive.isPending ? undefined : (url) => downloadArchive.mutate(url)}
            />
          )}

          {skippedGroups.length > 0 && (
            <>
              <label className="check small">
                <input type="checkbox" checked={compactSkipped} onChange={(e) => setCompactSkipped(e.target.checked)} />
                Compact skipped files
              </label>
              {compactSkipped ? (
                <SkippedFileGroup key={`${site}:${service}:${creatorId}:${postId}`} files={skippedGroups}>
                  {() => <div className="gallery gallery-small">{skippedGroups.map((g, i) => tile(g, wanted.length + i))}</div>}
                </SkippedFileGroup>
              ) : (
                <>
                  <div className="muted small skipped-head">Skipped ({skippedGroups.length})</div>
                  <div className="gallery gallery-small">
                    {skippedGroups.map((g, i) => tile(g, wanted.length + i))}
                  </div>
                </>
              )}
            </>
          )}

          {ordered.some((g) => g.local) && (
            <PostBoorus
              post={{ site, service, creatorId, postId }}
              names={new Map(ordered.flatMap((g) => (g.local ? [[g.local.id, g.file.name] as [number, string]] : [])))}
            />
          )}

          {(p.passwords?.length ?? 0) > 0 && (
            <div className="card passwords">
              {p.passwords!.map((pw) => (
                <div key={pw} className="row gap">
                  <span>🔑 Password:</span>
                  <code>{pw}</code>
                  {p.revisions?.some((r) => r.passwords.includes(pw)) && (
                    <span className="muted small">(from an earlier version)</span>
                  )}
                  <button
                    className="btn small"
                    onClick={() => navigator.clipboard.writeText(pw).then(() => notify("Password copied"))}
                  >
                    Copy
                  </button>
                </div>
              ))}
            </div>
          )}
          <Archives
            files={(local.data ?? []).filter((l) => isArchiveName(l.name))}
            postFiles={p.files}
            overlap={archiveLinks.data?.archives ?? []}
            postLink={postLink}
            onDeleted={refreshFiles}
            onExtracted={refreshFiles}
            onBrowse={(id, name) => setBrowsing({ id, name })}
          />

          {description && <>
            {description.fallback && <p className="muted small">Description from {SITE_LABELS[description.site]}</p>}
            <PostBody html={description.html} text={description.text} site={description.site} creatorId={description.creatorId} />
          </>}
          {p.embed && <EmbedCard embed={p.embed} />}
          <EarlierVersions
            revisions={p.revisions ?? []}
            site={site}
            service={service}
            creatorId={creatorId}
            postId={postId}
            baseUrl={info?.baseUrl ?? ""}
            showVideos={postVideos}
            local={local.data ?? []}
          />
          {p.autoTags && <AutoTagRow tags={p.autoTags} files={p.files} />}

          {showDetails && ordered.length > 0 && (
            <PostFileDetails
              post={{ site, service, creatorId, postId }}
              files={ordered}
              onOpen={(i) => openTile(ordered[i], i)}
              videoPreviewKey={(g, i) => previewKey(g as FileGroup, i, true)}
              thumb={(g, i) => (
                <FileThumb
                  f={thumbFile(g as FileGroup)}
                  src={previewSrc(g as FileGroup)}
                  showVideos={postVideos}
                  loadVideo={activeVideos.has(previewKey(g as FileGroup, i, true) ?? "")}
                  still={g.local && !g.local.unreachable && (g.file.kind !== "video" || g.local.hydrusOnly) ? thumbSrc(g.local.id) : null}
                  libraryId={g.local && !g.local.unreachable && !g.local.hydrusOnly ? g.local.id : undefined}
                />
              )}
            />
          )}
        </>
      )}
      {p && viewing != null && (
        <MediaViewer
          items={items}
          index={viewing}
          onIndex={setViewing}
          onClose={() => setViewing(null)}
          onPrevPost={newerId ? () => goPost(newerId, "newer", true) : undefined}
          onNextPost={olderId ? () => goPost(olderId, "older", true) : undefined}
          onDeleted={refreshFiles}
          onBlocked={refreshFiles}
          blockMerged={merged}
          upcoming={upcoming}
          onDownload={(i) => void downloadViewerFile(i)}
          actions={(i) => {
            const g = ordered[i];
            if (!g || !canQueue(g) || !canView(g)) return null;
            if (viewerQueued(g.file)) return <span className="badge">Queued</span>;
            const binding = showBinding(keys["viewer.download"]);
            return (
              <button
                disabled={!viewerQueue.isSuccess || downloadSelection.isPending}
                title={binding === "Off" ? "Download this file" : `Download this file (${binding})`}
                onClick={() => void downloadViewerFile(i)}
              >
                ⬇ Download
              </button>
            );
          }}
          onOtherVersion={(i) => {
            const t = ordered[i]?.version;
            if (t) flipVersion(t);
          }}
        />
      )}
      {browsing && <ExtractedView archiveId={browsing.id} name={browsing.name} onClose={() => setBrowsing(null)} />}
    </div>
  );
}

/** A file of a featured (few-file) post, shown large. */
/** Width / height of a file from the site's numbers; 4:3 until known. */
const fileRatio = (f: MediaFile) => (f.width && f.height ? f.width / f.height : 4 / 3);

function FeaturedFile({
  f,
  src,
  play,
  showVideos,
  loadVideo,
  children,
  frameWidth,
  onRatio,
}: {
  f: MediaFile;
  src: string | null;
  play?: boolean;
  showVideos: boolean;
  loadVideo: boolean;
  children?: React.ReactNode;
  frameWidth?: number;
  onRatio?: (r: number) => void;
}) {
  const picture = useHostPicture(f, src, showVideos);
  const showStill = f.kind !== "video" || showVideos;
  return (
    <FeatureMedia
      full={f.kind === "image" ? src : null}
      videoSrc={f.kind === "video" && loadVideo && (play || !f.thumbUrl) ? src : null}
      play={play && loadVideo}
      thumb={showStill ? f.thumbUrl ?? picture : null}
      thumbhash={showStill ? f.thumbhash : null}
      width={f.width}
      height={f.height}
      video={f.kind === "video"}
      frameWidth={frameWidth}
      onRatio={onRatio}
    >
      {children}
    </FeatureMedia>
  );
}

/** The picture a file host keeps for a file (MEGA, RedGifs), for files with no
 * thumbnail on the site and no copy on disk yet. */
function useHostPicture(f: MediaFile, src: string | null, showVideos: boolean): string | null {
  const want = (f.kind !== "video" || showVideos) && !f.thumbUrl && !src && ["MEGA", "RedGifs"].includes(externalHost(f.url) ?? "") && (f.kind === "image" || f.kind === "video");
  const q = useQuery({
    queryKey: ["hostPicture", f.url],
    queryFn: () => api.externalPicture(f.url),
    enabled: want,
    staleTime: Infinity,
    retry: false,
  });
  return want ? (q.data ?? null) : null;
}

/** A gallery tile's picture: the site's thumbnail, else the file itself
 * (a video shows a frame from 30% in). */
function FileThumb({ f, src, play, showVideos, loadVideo, still, libraryId }: {
  f: MediaFile; src: string | null; play?: boolean; showVideos: boolean; loadVideo?: boolean;
  still?: string | null; libraryId?: number;
}) {
  const icon = <FileIcon name={f.name} kind={f.kind} />;
  const picture = useHostPicture(f, src, showVideos);
  if (f.kind === "video" && !showVideos) return <Thumb url={null} fallback={icon} />;
  // Downloaded videos with a preview slot play muted.
  if (f.kind === "video" && loadVideo && play && src)
    return (
      <div className="thumb playing">
        <LoopVideo src={remote(src)} poster={cached(f.thumbUrl) ?? still ?? undefined} />
      </div>
    );
  if (f.thumbUrl) return <Thumb url={f.thumbUrl} thumbhash={f.thumbhash} fallback={icon} />;
  // Only Hydrus has it: its thumbnail (from its storage or API).
  if (still) return <Thumb url={still} direct thumbhash={f.thumbhash} fallback={icon} />;
  if (picture) return <Thumb url={picture} direct thumbhash={f.thumbhash} fallback={icon} />;
  if (src && f.kind === "image") return <Thumb url={src} direct thumbhash={f.thumbhash} fallback={icon} />;
  if (src && f.kind === "video" && loadVideo)
    return (
      <div className="thumb">
        <VideoStill src={remote(src)} libraryId={libraryId} />
      </div>
    );
  return <Thumb url={null} thumbhash={f.thumbhash} fallback={icon} />;
}

/** The link attached to a post (Patreon link posts), with its preview. */
function EmbedCard({ embed }: { embed: PostEmbed }) {
  let host = embed.url;
  try {
    host = new URL(embed.url).hostname.replace(/^www\./, "");
  } catch {
    /* shown as is */
  }
  return (
    <a
      className="embed-card"
      href={embed.url}
      title={embed.url}
      onClick={(e) => {
        e.preventDefault();
        void openUrl(embed.url);
      }}
    >
      <span className="muted small">🔗 Linked{embed.provider ? ` · ${embed.provider}` : ""}</span>
      <b>{embed.subject || host}</b>
      {embed.description && <span className="muted small embed-desc">{embed.description}</span>}
      <span className="small embed-url">{embed.url} ↗</span>
    </a>
  );
}

/** Downloaded archives of a post, with Extract (using the post's passwords). */
function Archives({
  files,
  postFiles,
  overlap,
  postLink,
  onDeleted,
  onExtracted,
  onBrowse,
}: {
  files: LocalFile[];
  postFiles: MediaFile[];
  overlap: ArchiveOverlap[];
  postLink: (id: string) => string;
  onDeleted: () => void;
  onExtracted: () => void;
  /** Show an extracted archive's files over the page. */
  onBrowse: (id: number, name: string) => void;
}) {
  const [open, setOpen] = useState<number | null>(null);
  const [busy, setBusy] = useState<number[]>([]);
  const [done, setDone] = useState<Record<number, string>>({});
  const snapshot = useStatusSnapshot(files.length > 0);
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useTauriEvent<JobEvent>("job", (e) => {
    if (e.kind === "extract" && e.done && files.some((f) => e.key === `extract:${f.id}`)) {
      void snapshot.refetch();
      onExtracted();
    }
  });
  if (!files.length) return null;
  const { plain, groups } = groupSplitParts(files, (f) => f.name, [...postFiles.map((f) => f.name), ...files.map((f) => f.name)]);
  const expected = groupSplitParts(postFiles, (f) => f.name).groups;
  const rows = plain.map((f) => ({ f, members: [f], name: f.name, total: 1, downloaded: 1, ready: true, spanned: false, grouped: false }));
  for (const [key, { stem, ext, parts }] of groups) {
    const members = [...parts.entries()].sort(([a], [b]) => a - b).flatMap(([, copies]) => copies);
    const f = members.find((m) => m.extractedTo) ?? members[0];
    const total = Math.max(...parts.keys(), ...(expected.get(key)?.parts.keys() ?? []));
    const raw = members.filter((m) => !m.unreachable && !m.hydrusOnly && m.dest !== m.extractedTo);
    const ready = ext !== "z" && raw.length === total && new Set(raw.map((m) => splitPart(m.name)?.number)).size === total;
    rows.push({ f, members, name: `${stem}.${ext === "z" ? "zip" : ext}`, total, downloaded: parts.size, ready, spanned: ext === "z", grouped: true });
  }
  const checking = snapshot.isFetching && !snapshot.isFetchedAfterMount;
  const run = async (f: LocalFile, password?: string, name = f.name) => {
    setBusy((ids) => ids.includes(f.id) ? ids : [...ids, f.id]);
    try {
      const r = await api.extractArchive(f.id, password);
      if (!mounted.current) return;
      if (r.status === "done") {
        setDone((d) => ({ ...d, [f.id]: r.dest }));
        onExtracted();
        notify(`Extracted ${r.files} files${r.password ? " (with the password)" : ""}${r.archiveDeleted ? " and deleted the archive" : ""}`);
      } else {
        const pw = window.prompt(
          r.tried
            ? `None of the ${r.tried} password(s) in the post opened ${name}. Enter the password:`
            : `${name} is password-protected. Enter the password:`,
        );
        if (pw) await run(f, pw, name);
      }
    } catch (e) {
      if (mounted.current) notify(String(e), "err");
    } finally {
      if (mounted.current) {
        setBusy((ids) => ids.filter((id) => id !== f.id));
        void snapshot.refetch();
      }
    }
  };
  return (
    <div className="card archives" id="post-archives">
      <h3>Archives</h3>
      {rows.map(({ f, members, name, total, downloaded, ready, spanned, grouped }) => {
        const o = overlap.find((x) => members.some((m) => m.id === x.archiveId) && x.members > 0);
        const progress = snapshot.data?.jobs.find((j) => members.some((m) => j.archive?.libraryId === m.id));
        const archiveJob = progress?.archive;
        const working = !!archiveJob || members.some((m) => busy.includes(m.id));
        const folder = f.extractedTo ?? done[f.id] ?? null;
        // Deleted after extracting: only its folder is left.
        const gone = members.every((m) => !!m.extractedTo && m.dest === m.extractedTo);
        const size = members.reduce((sum, m) => sum + (m.size ?? 0), 0);
        return (
        <div key={f.id} className="archive-entry">
        <div className="row between gap archive-row">
          <span className="ellipsis" title={f.dest}>
            <span className="archive-glyph">
              <ArchiveGlyph />
            </span>{" "}
            {f.extractedTo && !working ? (
              <button className="link-btn" title="Show the extracted files" onClick={() => onBrowse(f.id, name)}>
                {name}
              </button>
            ) : (
              name
            )}{" "}
            {grouped && <span className="muted small">· {downloaded}/{total} parts</span>}
            {size ? <span className="muted small">· {formatBytes(size)}</span> : null}
            {gone && <span className="muted small"> · deleted after extracting</span>}
          </span>
          <span className="row gap">
            {!gone && (
            <button
              className="btn small ghost danger-text"
              title="Delete from disk and never download it again"
              disabled={checking || working}
              onClick={async () => {
                if (!(await ask(`Delete “${name}” from disk?\n\nIt won't be downloaded again by post or bulk downloads.`))) return;
                try {
                  for (const member of members.filter((m) => m.dest !== m.extractedTo)) await api.deleteLibraryFile(member.id);
                  notify(`Deleted ${name}`);
                  onDeleted();
                } catch (e) {
                  notify(String(e), "err");
                }
              }}
            >
              Delete
            </button>
            )}
            {folder && !working && (
              <button
                className="btn small ghost"
                onClick={() =>
                  (f.extractedTo ? api.openExtractedFolder(f.id) : revealItemInDir(folder)).catch((e) => notify(String(e), "err"))
                }
              >
                Open folder
              </button>
            )}
            {!gone && (
            <button className="btn small" disabled={checking || working || !ready} onClick={() => run(f, undefined, name)}>
              {working ? (
                <>
                  <span className="spinner" /> {archiveJob?.phase ?? "Preparing"}…
                </>
              ) : checking ? "Checking…" : spanned ? "Spanned ZIP unsupported" : !ready ? "Missing parts" : folder ? "Extract again" : "Extract"}
            </button>
            )}
          </span>
        </div>
        {progress && archiveJob?.phase !== "Queued" && (
          <div className="archive-overlap muted small">
            <ArchiveJobProgress job={progress} />
          </div>
        )}
        {o && o.members > 0 && (
          <div className="muted small archive-overlap">
            {o.members} files
            {o.matched > 0 ? (
              <>
                {" · "}
                <button className="link-btn" onClick={() => setOpen(open === f.id ? null : f.id)}>
                  {o.matched} also posted on their own in {o.posts.length} post{o.posts.length === 1 ? "" : "s"}{" "}
                  {open === f.id ? "▴" : "▾"}
                </button>
              </>
            ) : (
              " · none posted elsewhere"
            )}
            {open === f.id && (
              <ul className="overlap-posts">
                {o.posts.map((p) => (
                  <li key={p.postId}>
                    <Link to={postLink(p.postId)}>{p.postTitle || p.postId}</Link>{" "}
                    <span className="muted">· {p.files} file{p.files === 1 ? "" : "s"}</span>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
        </div>
        );
      })}
    </div>
  );
}

/** The tags the tag rules give the post (and single files of it). */
function AutoTagRow({ tags, files }: { tags: AutoTags; files: MediaFile[] }) {
  const name = (url: string) => files.find((f) => f.url === url)?.name ?? "one file";
  const perFile = Object.entries(tags.files);
  if (!tags.post.length && !perFile.length) return null;
  return (
    <div className="tags auto-tags" title="From your tag rules (saved apart from the post's own tags)">
      {tags.post.map((t) => (
        <span key={t} className="badge auto-tag">
          {t}
        </span>
      ))}
      {perFile.map(([url, ts]) =>
        ts.map((t) => (
          <span key={url + t} className="badge auto-tag file" title={`Only ${name(url)}`}>
            {t} · {name(url)}
          </span>
        )),
      )}
    </div>
  );
}

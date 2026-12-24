import { ShareDrag } from "./ShareDrag";
import type React from "react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { FileBooruTags } from "./BooruTags";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl, revealItemInDir } from "@tauri-apps/plugin-opener";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api, BLOCKED_FILE, BLOCKED_POST, externalHost, type MediaKind, type SiteId } from "../lib/api";
import { ExtractedFileMenu, removeExtractedFile } from "./ExtractedFileMenu";
import { FileBlockMenu, confirmNeverDownload, type FileBlockMenuState } from "./FileBlockMenu";
import { SITE_LABELS } from "../lib/site";
import { Thumb } from "./Thumb";
import { FolderGlyph } from "./FileIcon";
import { notify } from "./Toasts";
import { ask } from "../lib/ask";
import { archiveMembers, kindFromName, relayed, remote } from "../lib/media";
import { holdLoopVideos } from "./LoopVideo";
import { PdfView, type PdfMode } from "./PdfView";
import { ExtractedFileRows, FileDetailRows, LibraryFileRows, detailsFor, useFileDetails, type BooruFileInfo, type DetailsFile, type PostKey } from "./FileDetails";
import { usePersistent } from "../lib/usePersistent";
import { inTextField, isKey, isWheel, useShortcutSettings, wheelBinding } from "../lib/shortcuts";

export interface ViewerItem {
  /** What the player loads: a media:// URL for local files, else the remote URL. */
  src: string;
  /** A cached or listed post whose file type is looked up when opened. */
  booruFile?: { booru: string; id: string };
  /** The file's name (shown in the details panel). */
  name: string;
  /** Its post on the booru or site, opened in the web browser from the bar. */
  link?: { label: string; url: string };
  kind: MediaKind;
  thumbhash?: string | null;
  /** Set when the file is on disk (download id). */
  localId?: number;
  extracted?: { archiveId: number; relPath: string };
  /** An extracted archive tile in the parent sequence, not a media URL. */
  archiveFolder?: number;
  dest?: string;
  /** Lower-quality stand-in, e.g. "720p". */
  quality?: string | null;
  /** Skipped by downloads (filter, lower resolution, …): Prev/Next pass over it. */
  skipped?: boolean;
  /** Hydrus has the file; hydrusOnly: only Hydrus has it. */
  inHydrus?: boolean;
  hydrusOnly?: boolean;
  /** Only Hydrus has it and it can't be read now: shown from the site instead. */
  unreachable?: boolean;
  /** Lower-quality streams of a remote file, best first (cum.st variants). */
  alternates?: { url: string; label: string }[];
  /** One of two versions of a file (file rules' twins): the labels, and
   * which one this is. V switches to the other. */
  version?: { labels: [string, string]; showingOther: boolean };
  /** The post it's in (a remote file): another site's copy is used if it won't load. */
  origin?: { site: SiteId; service: string; creatorId: string; postId: string; sha256?: string | null };
  /** For the details panel (I): the post and the file as the page knows it. */
  details?: { post: PostKey; file: DetailsFile };
  /** The file's hashes (or library file), for its booru tags in the
   * details panel. */
  hashes?: { libraryId?: number | null; md5?: string | null; sha256?: string | null };
  /** A booru post's file: its post data, for the details panel. */
  booru?: BooruFileInfo;
  neverDownload?: () => Promise<void>;
}

interface Props {
  items: ViewerItem[];
  index: number;
  onIndex: (i: number) => void;
  onClose: () => void;
  /** Filter the gallery that opened the viewer instead of browsing live. */
  onTagSearch?: (tag: string) => void;
  /** Past the first file: the previous (newer) post, opened at its last file. */
  onPrevPost?: () => void;
  /** Past the last file: the next (older) post, opened at its first file. */
  onNextPost?: () => void;
  /** More files in the same gallery (not a different creator post). */
  gallery?: { hasMore: boolean; loadedPages: number; fetchMore: () => Promise<number> };
  /** After a downloaded file was deleted from disk here. */
  onDeleted?: (item: ViewerItem, blacklisted?: boolean) => void;
  /** The next (older) post's first files, loaded ahead near the end. */
  upcoming?: ViewerItem[];
  /** Show the other version of the file at this index (V). */
  onOtherVersion?: (index: number) => void;
  /** More buttons for the file shown (e.g. download a booru post). */
  actions?: (index: number) => React.ReactNode;
  /** Links to the current file's containing posts, in Media info. */
  postLinks?: (index: number) => React.ReactNode[] | undefined;
  /** Download the file at this index (the download shortcut, Enter). */
  onDownload?: (index: number) => void;
  /** After a file was blocked or allowed again from the right-click menu. */
  onBlocked?: () => void;
  blockMerged?: boolean;
}

/** One confirmation and deletion path for the viewer and saved Booru cards. */
export async function removeSavedFile(id: number, name: string, blacklist: boolean) {
  const message = blacklist
    ? `Delete “${name}” from disk and blacklist it?

You can allow it again from the post page or the Blacklist.`
    : `Remove the saved copy of “${name}”?

It won't be blacklisted. Shared copies and files in Hydrus are kept.`;
  if (!(await ask(message))) return false;
  await api.deleteLibraryFile(id, blacklist);
  notify(blacklist ? `Deleted ${name}` : `Removed the saved copy of ${name}`);
  return true;
}

/** Files loaded ahead of the one shown: pictures and videos. */
const AHEAD = 3;
const BEHIND = 1;

function nearbyIndices(items: ViewerItem[], index: number, step: -1 | 1, limit: number): number[] {
  const found: number[] = [];
  for (let i = index + step; i >= 0 && i < items.length && found.length < limit; i += step) {
    if (!items[i].skipped) found.push(i);
  }
  return found;
}

/** What can be loaded ahead: pictures on disk, and pictures and videos the
 * site serves directly (not host pages such as MEGA or RedGifs links).
 * Videos on disk start at once anyway. */
function preloadable(it: ViewerItem): boolean {
  if (it.booruFile || (it.kind !== "image" && it.kind !== "video")) return false;
  if (it.localId != null) return it.kind === "image";
  const host = externalHost(it.src);
  return !host || host === "catbox";
}

/**
 * Full screen for the viewer: the app window goes full screen and the
 * viewer (which covers the window) fills it. Unlike a video's own full
 * screen, this lasts while moving to the next file or post, and the arrow
 * keys keep working. Kept outside the component, which is remounted when
 * the viewer runs on into another post.
 */
let fullscreen = false;
async function setFullscreen(on: boolean) {
  if (fullscreen === on) return;
  fullscreen = on;
  try {
    await getCurrentWindow().setFullscreen(on);
  } catch {
    fullscreen = false;
  }
}

const NO_ZOOM = { s: 1, x: 0, y: 0 };
type DetailsMode = "Off" | "Auto" | "Pinned";
// First press from Off always reveals details for keyboard/touch users.
const NEXT_DETAILS: Record<DetailsMode, DetailsMode> = { Off: "Pinned", Pinned: "Auto", Auto: "Off" };
// A speculative read is optional; large originals open without it.
const ARCHIVE_WARM_LIMIT = 16 * 1024 * 1024;

/** One viewer with a reversible detour through an extracted folder. */
export function MediaViewer(props: Props) {
  const archiveId = props.items[props.index]?.archiveFolder;
  const [opened, setOpened] = useState<number>();
  const [memberIndex, setMemberIndex] = useState(0);
  const [entryImage, setEntryImage] = useState<string>();
  const entering = archiveId != null && opened === archiveId;
  const listing = useQuery({
    queryKey: ["extracted", archiveId],
    queryFn: () => api.listExtracted(archiveId!),
    enabled: archiveId != null,
    retry: false,
    staleTime: 15_000,
  });
  const viewable = useMemo(() => archiveId != null
    ? archiveMembers(archiveId, listing.data).filter(({ item }) =>
      item.kind === "image" || item.kind === "video" || item.kind === "audio" || item.kind === "pdf")
    : [], [archiveId, listing.data]);
  const members = useMemo(() => viewable.map(({ item }) => item), [viewable]);
  const first = viewable[0];
  const warmImage = !entering && !listing.isError && first?.item.kind === "image" && first.size <= ARCHIVE_WARM_LIMIT
    && !window.matchMedia("(prefers-reduced-motion: reduce)").matches ? first.item.src : undefined;
  const leave = () => { setOpened(undefined); setEntryImage(undefined); };
  if (entering && members[memberIndex]) {
    const advance = () => {
      leave();
      const after = nearbyIndices(props.items, props.index, 1, 1)[0];
      if (after != null) props.onIndex(after);
      else props.onNextPost?.();
    };
    return <Viewer items={members} index={memberIndex}
      onIndex={(i) => { setEntryImage(undefined); setMemberIndex(i); }}
      entryImage={entryImage}
      onDeleted={() => {
        setEntryImage(undefined);
        if (members.length <= 1) leave();
        else setMemberIndex(Math.min(memberIndex, members.length - 2));
      }}
      onClose={leave} onArchiveExit={(step) => step === 1 ? advance() : leave()} />;
  }
  const archiveNote = entering
    ? listing.isFetching ? "Reading the extracted folder…"
      : listing.isError ? "Couldn’t open the folder. Click to try again."
      : "No viewable files in this folder."
    : undefined;
  return <Viewer {...props}
    onIndex={(i) => { leave(); props.onIndex(i); }}
    warmArchiveImage={warmImage}
    onOpenArchive={archiveId == null ? undefined : (warm) => {
      setEntryImage(warm ? warmImage : undefined);
      setMemberIndex(0);
      setOpened(archiveId);
      if (listing.isError) void listing.refetch();
    }}
    archiveNote={archiveNote} />;
}

/** Downloaded files play from disk; the rest stream from the site. */
function Viewer({ items, index, onIndex, onClose, onTagSearch, onPrevPost, onNextPost, gallery, onDeleted, upcoming, onOtherVersion, actions, onDownload, onBlocked, postLinks, blockMerged, onOpenArchive, onArchiveExit, archiveNote, warmArchiveImage, entryImage }: Props & {
  onOpenArchive?: (warm: boolean) => void;
  onArchiveExit?: (step: -1 | 1) => void;
  archiveNote?: string;
  warmArchiveImage?: string;
  entryImage?: string;
}) {
  const item = items[index];
  const booruFile = item?.booruFile;
  const fileName = useQuery({
    // The type belongs to the post even if a local copy arrives while open.
    queryKey: ["booruFileName", booruFile, item?.localId],
    queryFn: () => api.booruFileName(booruFile!.booru, booruFile!.id, item?.localId),
    enabled: !!booruFile,
    staleTime: 20 * 60_000,
    retry: false,
  });
  const f = item && booruFile && fileName.data ? { ...item, kind: kindFromName(fileName.data) } : item;
  const [blockMenu, setBlockMenu] = useState<FileBlockMenuState | null>(null);
  const [memberMenu, setMemberMenu] = useState<{ x: number; y: number } | null>(null);
  const qc = useQueryClient();
  const open = !!f;
  // Card videos behind the viewer pause so the open file plays smoothly.
  useEffect(() => (open ? holdLoopVideos() : undefined), [open]);
  const close = () => {
    void setFullscreen(false);
    onClose();
  };
  const [isFull, setIsFull] = useState(fullscreen);
  const [storedDetails, setDetailsMode] = usePersistent<DetailsMode | boolean>("viewer-details", "Off");
  // Preserve the previous on/off setting when reading an older installation.
  const detailsMode = storedDetails === true || storedDetails === "Pinned" ? "Pinned" : storedDetails === "Auto" ? "Auto" : "Off";
  const detailsArea = useRef<HTMLDivElement>(null);
  const detailsButton = useRef<HTMLButtonElement>(null);
  const [detailsHover, setDetailsHover] = useState(false);
  const detailsKey = JSON.stringify([index, f?.src]);
  const [detailsFocusedItem, setDetailsFocusedItem] = useState<string | null>(null);
  const detailsFocus = detailsFocusedItem === detailsKey;
  useEffect(() => setDetailsFocusedItem(null), [detailsKey]);
  const [tagMenuOpen, setTagMenuOpen] = useState(false);
  const canShowDetails = !!(f?.extracted || f?.details || f?.hashes || f?.booru);
  const showInfo = detailsMode === "Pinned" || (detailsMode === "Auto" && (detailsHover || detailsFocus || tagMenuOpen));
  const cycleDetails = () => {
    if (detailsFocus) detailsButton.current?.focus({ preventScroll: true });
    setDetailsMode(NEXT_DETAILS[detailsMode]);
    setDetailsFocusedItem(null);
  };
  const trackDetailsPointer = (e: React.PointerEvent) => {
    if (!detailsArea.current || e.pointerType === "touch" || e.buttons) return;
    const { left, right, top, bottom } = detailsArea.current.getBoundingClientRect();
    setDetailsHover(e.clientX >= left && e.clientX <= right && e.clientY >= top && e.clientY <= bottom);
  };
  const { keys, reverseWheelNav, reverseWheelZoom } = useShortcutSettings();
  // Zoomed picture: scale and offset (px), reset for each file.
  const [zoom, setZoom] = useState(NO_ZOOM);
  const zoomRef = useRef<HTMLDivElement>(null);
  const [warmFailed, setWarmFailed] = useState<string>();
  const stageRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const restoreViewerFocus = (e: Event) => {
      const stage = stageRef.current;
      const media = e.target;
      // Chromium's native media controls can consume key presses before
      // they reach the document. Reclaim focus after the control completes
      // a seek or toggles playback, without intercepting the control itself.
      if (media instanceof HTMLMediaElement && stage?.contains(media)) {
        requestAnimationFrame(() => {
          if (stage.isConnected && document.activeElement === media) stage.focus({ preventScroll: true });
        });
      }
    };
    const events = ["seeked", "play", "pause"];
    for (const type of events) window.addEventListener(type, restoreViewerFocus, true);
    return () => {
      for (const type of events) window.removeEventListener(type, restoreViewerFocus, true);
    };
  }, []);
  const dragged = useRef(false);
  useEffect(() => setZoom(NO_ZOOM), [f?.src]);
  /** Zoom by `factor` keeping the point (cx, cy) on screen where it is
   *  (the middle when not given). */
  const zoomBy = (factor: number, cx?: number, cy?: number) => {
    const el = zoomRef.current;
    const stage = stageRef.current;
    if (!el || !stage) return;
    const box = stage.getBoundingClientRect();
    const px = (cx ?? box.left + box.width / 2) - box.left - el.offsetLeft;
    const py = (cy ?? box.top + box.height / 2) - box.top - el.offsetTop;
    setZoom((z) => {
      const s = Math.min(20, Math.max(1, z.s * factor));
      if (s === 1) return NO_ZOOM;
      const k = s / z.s;
      return { s, x: px - (px - z.x) * k, y: py - (py - z.y) * k };
    });
  };
  // The wheel: zoom pictures, or move between files. Not passive, so the
  // window's own Ctrl+wheel zoom doesn't happen meanwhile.
  const wheelState = useRef({ sum: 0, until: 0 });
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const onWheel = (e: WheelEvent) => {
      const b = wheelBinding(e);
      if (isWheel(b, keys["viewer.zoom"]) && f?.kind === "image") {
        e.preventDefault();
        zoomBy(Math.exp((reverseWheelZoom ? 1 : -1) * e.deltaY * 0.0015), e.clientX, e.clientY);
        return;
      }
      if (e.ctrlKey) e.preventDefault();
      if (pdf && pdfMode === "scroll") return;
      if (!isWheel(b, keys["viewer.wheelNav"]) || Math.abs(e.deltaY) < Math.abs(e.deltaX)) return;
      e.preventDefault();
      // Pages can turn on every notch; keep the old throttle for whole files.
      const w = wheelState.current;
      const now = Date.now();
      const pdfPaging = pdf && pdfPages > 0;
      const delta = pdfPaging
        ? e.deltaY * (e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? 100 : 1)
        : e.deltaY;
      const withinPdf = pdfPaging && (delta > 0 ? pdfPage < pdfPages : pdfPage > 1);
      if (!withinPdf && now < w.until) return;
      w.sum += delta;
      if (Math.abs(w.sum) < 40) return;
      const down = w.sum > 0;
      const steps = Math.min(12, Math.max(1, Math.round(Math.abs(w.sum) / 100)));
      w.sum = 0;
      w.until = now + 220;
      if (pdfPaging && (down ? pdfPage < pdfPages : pdfPage > 1)) {
        setPdfPage((n) => Math.max(1, Math.min(pdfPages, n + (down ? steps : -steps))));
        return;
      }
      if (down !== reverseWheelNav) next?.();
      else prev?.();
    };
    stage.addEventListener("wheel", onWheel, { passive: false });
    return () => stage.removeEventListener("wheel", onWheel);
  });
  // Dragging a zoomed picture moves it.
  const startDrag = (e: React.MouseEvent) => {
    if (zoom.s === 1 || e.button !== 0) return;
    e.preventDefault();
    const start = { x: e.clientX, y: e.clientY, zx: zoom.x, zy: zoom.y };
    dragged.current = false;
    const move = (m: MouseEvent) => {
      if (Math.abs(m.clientX - start.x) + Math.abs(m.clientY - start.y) > 3) dragged.current = true;
      setZoom((z) => ({ ...z, x: start.zx + m.clientX - start.x, y: start.zy + m.clientY - start.y }));
    };
    const up = () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  };
  const toggleFull = () => {
    const on = !fullscreen;
    void setFullscreen(on).then(() => setIsFull(fullscreen));
  };
  // A video's own full-screen button (or double-click) becomes the
  // viewer's full screen.
  useEffect(() => {
    const onChange = () => {
      const el = document.fullscreenElement;
      if (el && el.tagName === "VIDEO") {
        void document.exitFullscreen().catch(() => {});
        void setFullscreen(true).then(() => setIsFull(fullscreen));
      }
    };
    document.addEventListener("fullscreenchange", onChange);
    document.addEventListener("webkitfullscreenchange", onChange);
    return () => {
      document.removeEventListener("fullscreenchange", onChange);
      document.removeEventListener("webkitfullscreenchange", onChange);
      // Left without Close (e.g. the post page changed): keep full screen
      // only if a viewer opens again right away.
      window.setTimeout(() => {
        if (fullscreen && !document.querySelector(".viewer")) void setFullscreen(false);
      }, 1500);
    };
  }, []);
  // Links to hosts whose page isn't the file (RedGifs) play from the
  // host's media URL until the file is downloaded.
  const resolve = !!f && f.localId == null && externalHost(f.src) === "RedGifs";
  const media = useQuery({
    queryKey: ["externalMedia", f?.src],
    queryFn: () => api.externalMedia(f!.src),
    enabled: resolve,
    staleTime: 30 * 60_000,
    retry: false,
  });
  // Files that wouldn't load (by URL): the same file is then looked up in
  // the post on the creator's other sites (by SHA-256) and shown from there.
  const [failed, setFailed] = useState<Record<string, true>>({});
  const own = resolve ? (media.data ?? null) : (f?.src ?? null);
  const ownFailed = !!f && f.localId == null && !!own && !!failed[own];
  const lookElsewhere = ownFailed && !!f.origin;
  const elsewhere = useQuery({
    queryKey: ["fileElsewhere", f?.src],
    queryFn: () => api.fileElsewhere(f!.origin!, f!.src),
    enabled: lookElsewhere,
    staleTime: 30 * 60_000,
    retry: false,
  });
  // Then: the same file on another site; then the site's lower-quality
  // streams (cum.st video variants), best first.
  const found = lookElsewhere ? (elsewhere.data ?? null) : null;
  const alt = found && !failed[found.url] ? found : null;
  const lower = ownFailed && !alt && !elsewhere.isFetching ? (f.alternates ?? []).find((a) => !failed[a.url]) ?? null : null;
  const src = alt ? alt.url : lower ? lower.url : found && failed[found.url] ? found.url : own;
  const broken = !!src && !!failed[src];
  const fail = (url: string | null) => url && setFailed((m) => (m[url] ? m : { ...m, [url]: true }));
  // A video that announces itself but never sends anything (cum.st has
  // files stored empty) shows no error: give it a while to start.
  const [started, setStarted] = useState<string | null>(null);
  // Save playback before a stream unmounts. Only carry it to a local copy
  // of the same item, not to a video reached by navigating the viewer.
  const video = useRef<HTMLVideoElement>(null);
  type Playback = { time: number; paused: boolean };
  const carry = useRef<(Playback & { src?: string }) | null>(null);
  const detachedStream = useRef<(Playback & { key: string; src: string }) | null>(null);
  const itemKey = f?.details
    ? JSON.stringify([index, f.details.post.site, f.details.post.service, f.details.post.creatorId, f.details.post.postId, f.details.file.file.url])
    : f?.booru ? JSON.stringify([index, f.booru.url, f.booru.postId]) : null;
  const local = f?.localId != null || !!f?.extracted;
  const attachVideo = useCallback((v: HTMLVideoElement | null) => {
    if (!v || !src) return;
    video.current = v;
    const old = detachedStream.current;
    detachedStream.current = null;
    if (carry.current?.src && carry.current.src !== src) carry.current = null;
    if (local && itemKey && old?.key === itemKey && old.src !== src) {
      carry.current = { time: old.time, paused: old.paused, src };
    }
    return () => {
      video.current = null;
      if (!local && itemKey && v.readyState >= 1 && Number.isFinite(v.currentTime)) {
        detachedStream.current = { key: itemKey, src, time: v.currentTime, paused: v.paused };
      }
    };
  }, [itemKey, local, src]);
  const restorePlayback = (v: HTMLVideoElement, url: string) => {
    const c = carry.current;
    if (v !== video.current || !c || (c.src && c.src !== url)) return;
    carry.current = null;
    v.currentTime = Math.min(c.time, Number.isFinite(v.duration) ? v.duration : c.time);
    if (c.paused) v.pause();
    else v.play().catch(() => {});
  };
  useLayoutEffect(() => {
    if (!video.current) {
      detachedStream.current = null;
      if (carry.current?.src) carry.current = null;
    }
  }, [src, f?.kind]);
  // Versions already shown stay loaded (hidden, paused) while this file is
  // open, so flipping back is instant. Nothing is loaded before the first
  // flip.
  const [warm, setWarm] = useState<string[]>([]);
  useEffect(() => setWarm([]), [index]);
  const flipVersion = () => {
    const v = video.current;
    carry.current = v && f?.kind === "video" ? { time: v.currentTime, paused: v.paused } : null;
    if (v && src && f?.kind === "video") {
      v.pause();
      setWarm((w) => (w.includes(src) ? w : [...w, src]));
    }
    onOtherVersion?.(index);
  };
  // Flipped to a version that's already loaded: no load event comes, so
  // carry the time over here.
  useEffect(() => {
    const v = video.current;
    if (!v || !src || v.readyState < 1) return;
    setStarted(src);
    restorePlayback(v, src);
  }, [src]);
  useEffect(() => {
    if (f?.kind !== "video" || !src || f.localId != null || started === src || failed[src]) return;
    const t = window.setTimeout(() => fail(src), 15_000);
    return () => window.clearTimeout(t);
  }, [src, started, f?.kind, f?.localId]);
  // Navigation and preloading agree on which neighboring files to skip.
  const ahead = nearbyIndices(items, index, 1, AHEAD);
  const behind = nearbyIndices(items, index, -1, BEHIND);
  const before = behind[0] ?? -1;
  const after = ahead[0] ?? items.length;
  const atStart = before < 0;
  const atEnd = after >= items.length;
  const prevFile = atStart ? (onArchiveExit ? () => onArchiveExit(-1) : onPrevPost) : () => onIndex(before);
  const galleryKey = JSON.stringify([index, f?.link?.url ?? f?.src]);
  const pendingPage = useRef<object | null>(null);
  const [pageMove, setPageMove] = useState<{ key: string; result: number | "error" | null } | null>(null);
  const [pageNote, setPageNote] = useState<{ key: string; text: string } | null>(null);
  const loadMore = () => {
    if (!gallery?.hasMore || pendingPage.current) return;
    const token = {};
    pendingPage.current = token;
    setPageNote(null);
    setPageMove({ key: galleryKey, result: null });
    void gallery.fetchMore().then(
      (result) => {
        if (pendingPage.current === token) setPageMove({ key: galleryKey, result });
      },
      () => {
        if (pendingPage.current === token) setPageMove({ key: galleryKey, result: "error" });
      },
    );
  };
  // Wait until the shared gallery has rendered the fetched page. Leaving
  // the current item cancels the advance, not the gallery's fetch.
  useLayoutEffect(() => {
    if (!pageMove) return;
    const result = pageMove.result;
    if (pageMove.key !== galleryKey || !gallery) {
      pendingPage.current = null;
      setPageMove(null);
      return;
    }
    if (result == null || (typeof result === "number" && gallery.loadedPages < result)) return;
    pendingPage.current = null;
    setPageMove(null);
    if (result === "error") {
      setPageNote({ key: galleryKey, text: "Couldn't load the next page. Try Next again." });
    } else if (after < items.length) {
      onIndex(after);
    } else {
      setPageNote({ key: galleryKey, text: gallery.hasMore ? "No viewable files on this page." : "No more files." });
    }
  }, [pageMove, galleryKey, gallery, after, items.length, onIndex]);
  useLayoutEffect(() => () => { pendingPage.current = null; }, []);
  const nextFile = pageMove ? undefined : atEnd
    ? (onArchiveExit ? () => onArchiveExit(1) : onNextPost ?? (gallery?.hasMore ? loadMore : undefined))
    : () => onIndex(after);
  // A PDF: next / previous turn its pages first, then move on to the files
  // around it. Coming back to one from the file after it starts at its end.
  const pdf = !!f && f.kind === "pdf";
  const [pdfMode, setPdfMode] = usePersistent<PdfMode>("viewer-pdf-mode", "page");
  const [pdfPage, setPdfPage] = useState(1);
  const [pdfPages, setPdfPages] = useState(0);
  const fromAfter = useRef(false);
  useEffect(() => {
    setPdfPages(0);
    setPdfPage(1);
  }, [f?.src]);
  const onPdfPages = (n: number) => {
    setPdfPages(n);
    if (fromAfter.current) setPdfPage(n);
    fromAfter.current = false;
  };
  const prev = pdf && pdfPage > 1 ? () => setPdfPage(pdfPage - 1) : prevFile && (() => ((fromAfter.current = true), prevFile()));
  const next = pdf && pdfPage < pdfPages ? () => setPdfPage(pdfPage + 1) : nextFile && (() => ((fromAfter.current = false), nextFile()));
  // The next few files (on into the next post near the end) and the one
  // before, loaded in the background so moving on shows them at once.
  const preload = [
    ...ahead.map((i) => items[i]),
    ...(upcoming ?? []).slice(0, AHEAD - ahead.length),
    ...behind.map((i) => items[i]),
  ].filter((it) => preloadable(it) && it.src !== f?.src);
  const removable = !!f && !f.hydrusOnly && !f.unreachable && f.archiveFolder == null;
  const canDelete = removable && (f?.localId != null || !!f?.extracted) && !!onDeleted;
  const remoteSkip = f?.details?.file.skipReason;
  const canBlock = removable && !f?.extracted && f?.localId == null && !!(
    f?.neverDownload || (f?.details && onBlocked
      && remoteSkip !== BLOCKED_FILE && remoteSkip !== BLOCKED_POST && remoteSkip !== "deleted by you")
  );
  const removing = useRef(false);
  const remove = async (blacklist = true) => {
    if (!f || removing.current || (!canDelete && (!blacklist || !canBlock))) return;
    removing.current = true;
    try {
      if (f.extracted && onDeleted) {
        if (await removeExtractedFile(qc, f.extracted, blacklist)) onDeleted(f, blacklist);
      } else if (f.localId != null && onDeleted) {
        if (await removeSavedFile(f.localId, f.name, blacklist)) onDeleted(f, blacklist);
      } else if (await confirmNeverDownload(f.name)) {
        if (f.neverDownload) {
          await f.neverDownload();
        } else if (f.details && onBlocked) {
          const { post, file } = f.details;
          await api.blockViewerAttachment({ siteId: post.site, service: post.service, creatorId: post.creatorId }, post.postId, file.file.url, !!blockMerged);
          onBlocked();
        }
        notify(`“${f.name}” won't be downloaded`);
      }
    } catch (e) {
      notify(String(e), "err");
    } finally {
      removing.current = false;
    }
  };
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (memberMenu && e.key === "Escape") { e.preventDefault(); setMemberMenu(null); return; }
      if (e.defaultPrevented || e.isComposing || (e.key === "Escape" && tagMenuOpen)) return;
      const act = (fn: () => void) => {
        e.preventDefault();
        // A handled viewer binding belongs to this overlay, not the
        // native media controls or the page beneath it.
        e.stopImmediatePropagation();
        fn();
      };
      if (isKey(e, keys["viewer.close"])) return act(() => {
        // Leaves full screen first, then closes.
        if (fullscreen) void setFullscreen(false).then(() => setIsFull(false));
        else onClose();
      });
      if (inTextField(e) && !e.composedPath().some((node) => node instanceof HTMLMediaElement)) return;
      if (isKey(e, keys["viewer.close2"])) return act(close);
      if (isKey(e, keys["viewer.version"]) && f?.version && onOtherVersion) return act(flipVersion);
      if (canShowDetails && isKey(e, keys["viewer.details"])) return act(() => { if (!e.repeat) cycleDetails(); });
      if (isKey(e, keys["viewer.fullscreen"])) return act(toggleFull);
      if (isKey(e, keys["viewer.download"]) && onDownload) {
        // Let Enter activate a focused control once, not also the file shortcut.
        const control = (e.key === "Enter" || e.key === " ") && e.composedPath().some((node) =>
          node instanceof Element && node.matches("button, a[href], [role=button], [role=menuitem], summary"),
        );
        if (blockMenu || memberMenu || document.querySelector('dialog[open], [role="dialog"]')) return;
        if (control && !e.repeat) return;
        return act(() => { if (!e.repeat) onDownload(index); });
      }
      const deleteOnly = isKey(e, keys["viewer.deleteLocal"]);
      if ((deleteOnly && canDelete) || (isKey(e, keys["viewer.delete"]) && (canDelete || canBlock))) {
        if (blockMenu || memberMenu || document.querySelector('dialog[open], [role="dialog"]')) return;
        return act(() => { if (!e.repeat) void remove(!deleteOnly); });
      }
      if (f?.kind === "image") {
        if (isKey(e, keys["viewer.zoomIn"])) return act(() => zoomBy(1.25));
        if (isKey(e, keys["viewer.zoomOut"])) return act(() => zoomBy(0.8));
        if (isKey(e, keys["viewer.zoomReset"])) return act(() => setZoom(NO_ZOOM));
      }
      const back = isKey(e, keys["viewer.prev"]);
      if (!back && !isKey(e, keys["viewer.next"])) return;
      // Holding the key doesn't run on into the next post, or seek the
      // media when the focused native controls would otherwise handle it.
      act(() => {
        if (e.repeat && (back ? atStart : atEnd)) return;
        if (back) prev?.();
        else next?.();
      });
    };
    window.addEventListener("keydown", onKey, { capture: true });
    return () => window.removeEventListener("keydown", onKey, { capture: true });
  });
  if (!f) return null;
  // On the page's body: a card or panel it's opened from can't box it in.
  return createPortal(
    <div className={`viewer${isFull ? " full" : ""}`} onClick={close}
      onPointerMove={trackDetailsPointer} onPointerLeave={() => setDetailsHover(false)}>
      {memberMenu && f.extracted && <ExtractedFileMenu {...memberMenu} name={f.name} onClose={() => setMemberMenu(null)}
        onRemove={(blacklist) => void remove(blacklist)} />}
      {blockMenu && f.details && (
        <FileBlockMenu
          at={blockMenu}
          post={{ ...f.details.post, id: f.details.post.postId }}
          onClose={() => setBlockMenu(null)}
          onChanged={() => {
            if (blockMenu.localId != null) onDeleted?.(f);
            onBlocked?.();
          }}
          onAllow={(url, name) =>
            void api
              .undeleteFile(f.details!.post.site, f.details!.post.service, f.details!.post.creatorId, f.details!.post.postId, url)
              .then(() => {
                notify(`${name} can be downloaded again`);
                onBlocked?.();
              })
              .catch((e) => notify(String(e), "err"))
          }
        />
      )}
      <div
        className="viewer-stage"
        ref={stageRef}
        tabIndex={-1}
        onContextMenu={(e) => {
          // Block the file (and delete it, if downloaded) from here.
          if (f.extracted && canDelete) {
            e.preventDefault(); e.stopPropagation();
            setMemberMenu({ x: e.clientX, y: e.clientY });
            return;
          }
          const d = f.details;
          if (!d || f.hydrusOnly || f.archiveFolder != null) return;
          e.preventDefault();
          e.stopPropagation();
          const skip = d.file.skipReason;
          setBlockMenu({
            x: e.clientX,
            y: e.clientY,
            files: d.file.sources,
            blocked: !d.file.local && (skip === BLOCKED_FILE || skip === "deleted by you"),
            localId: f.localId,
            sha256: d.file.local?.sha256,
          });
        }}
        onClick={(e) => {
          e.stopPropagation();
          // The end of dragging a zoomed picture, or a click on it while zoomed.
          if (dragged.current || zoom.s > 1) {
            dragged.current = false;
            return;
          }
          if (onEmptySpace(e)) close();
        }}
      >
        {/* Keep the same image element on entry, even if it is still loading.
            The local media response uses no-cache, so replacing the element
            on click could read the original twice. */}
        {(f.kind === "image" && f.archiveFolder == null && (!booruFile || fileName.data) || (warmArchiveImage && warmArchiveImage !== warmFailed)) && (
          <div
            ref={zoomRef}
            className={warmArchiveImage ? "viewer-archive-warm" : `viewer-zoom${zoom.s > 1 ? " zoomed" : ""}${entryImage && src === entryImage ? " viewer-archive-enter" : ""}`}
            aria-hidden={warmArchiveImage ? true : undefined}
            style={zoom.s > 1 && !warmArchiveImage ? { transform: `translate(${zoom.x}px, ${zoom.y}px) scale(${zoom.s})` } : undefined}
            onMouseDown={warmArchiveImage ? undefined : startDrag}
            onDoubleClick={warmArchiveImage ? undefined : () => setZoom(NO_ZOOM)}
            title={!warmArchiveImage && zoom.s > 1 ? `${Math.round(zoom.s * 100)}%: drag to move, double-click to fit` : undefined}
          >
            <Thumb key={warmArchiveImage ?? src ?? f.src} url={warmArchiveImage ?? src}
              thumbhash={warmArchiveImage ? undefined : f.thumbhash} direct className="viewer-img"
              retry={!warmArchiveImage} onError={() => warmArchiveImage ? setWarmFailed(warmArchiveImage) : fail(src)} />
          </div>
        )}
        {f.archiveFolder != null && onOpenArchive ? (
          <button className="viewer-archive" onClick={(e) => {
            e.stopPropagation();
            const img = zoomRef.current?.querySelector("img.loaded");
            onOpenArchive(!!warmArchiveImage && !!img && !window.matchMedia("(prefers-reduced-motion: reduce)").matches);
          }}>
            <span className="file-icon file-glyph archive"><FolderGlyph size={60} /><span className="file-ext">EXTRACTED</span></span>
            <b>{f.name}</b>
            <span className="muted small">{archiveNote ?? "View extracted files"}</span>
          </button>
        ) : booruFile && !fileName.data ? (
          <div className="viewer-note" role="status">
            {fileName.isFetching ? "Finding the file…" : <>
              Couldn't load the file from this booru.{" "}
              <button className="btn small" onClick={() => void fileName.refetch()}>Retry</button>
            </>}
          </div>
        ) : f.kind === "video" ? (
          src &&
          (warm.includes(src) ? warm : [...warm, src]).map((s) =>
            s !== src ? (
              <video key={s} src={remote(s)} preload="auto" style={{ display: "none" }} />
            ) : (
            <video
              key={src}
              ref={attachVideo}
              src={remote(src)}
              controls
              autoPlay
              loop
              onLoadedMetadata={(e) => {
                setStarted(src);
                restorePlayback(e.currentTarget, src);
              }}
              onError={() => fail(src)}
              controlsList="nofullscreen"
              onDoubleClick={(e) => {
                e.preventDefault();
                toggleFull();
              }}
            />
            ),
          )
        ) : f.kind === "pdf" ? (
          src && (
            <PdfView
              key={src}
              exportId={f.hydrusOnly ? undefined : f.localId}
              // Read by pdf.js (a fetch), so always through the app's server.
              url={src.startsWith("http://127.0.0.1") ? src : relayed(src)}
              mode={pdfMode}
              page={pdfPage}
              onPage={setPdfPage}
              onPages={onPdfPages}
              onError={() => fail(src)}
            />
          )
        ) : f.kind === "audio" ? (
          <audio key={f.src} src={remote(f.src)} controls autoPlay />
        ) : f.kind === "image" ? null : (
          <div className="muted">This file type can't be previewed. {f.localId != null && "Use “Open” to view it."}</div>
        )}
        {ownFailed && (elsewhere.isFetching || broken || (!alt && !lower)) && (
          <div className="viewer-note" onClick={(e) => e.stopPropagation()}>
            {elsewhere.isFetching
              ? "This file won't load from the site; looking for it on the creator's other sites…"
              : `This file won't load from the site${found ? ` or from ${SITE_LABELS[found.site]}` : f.origin ? ", none of the creator's other sites has it" : ""}${f.alternates?.length ? ", and neither do its lower-quality versions" : ""}.`}
          </div>
        )}
      </div>
      <div className="viewer-preload" aria-hidden>
        {preload.map((it) =>
          it.kind === "video" ? (
            // Only the start of a video (its header and first frames), not
            // the whole file: enough to start playing straight away.
            <video key={it.src} src={remote(it.src)} preload="metadata" muted playsInline />
          ) : (
            <img key={it.src} src={remote(it.src)} alt="" decoding="async" />
          ),
        )}
      </div>
      {canShowDetails && detailsMode !== "Off" && (
        <div className="viewer-details-area" ref={detailsArea}
          onFocusCapture={(e) => { if (e.currentTarget.contains(e.target)) setDetailsFocusedItem(detailsKey); }}
          onBlurCapture={(e) => { if (!e.currentTarget.contains(e.relatedTarget)) setDetailsFocusedItem(null); }}
        >
          {showInfo && <ViewerDetails key={detailsKey} item={f} index={index} count={items.length}
            onTagMenuOpen={setTagMenuOpen} postLinks={postLinks?.(index)}
            onTagSearch={onTagSearch && ((tag) => {
              onTagSearch(tag);
              close();
            })}
          />}
        </div>
      )}
      <div className="viewer-bar" onClick={(e) => e.stopPropagation()}>
        <button disabled={!prev} onClick={() => prev?.()}>
          {pdf && pdfPage > 1 ? "‹ Page" : atStart && onArchiveExit ? "‹ Archive" : atStart && onPrevPost ? "‹ Newer post" : "‹ Prev"}
        </button>
        {pdf && pdfPages > 0 && (
          <>
            <span className="pdf-counter" title="Page of the PDF">
              Page {pdfPage} / {pdfPages}
            </span>
            <button
              title={pdfMode === "page" ? "Show the pages under each other and scroll through them" : "Show one page at a time, fitted to the window"}
              onClick={() => setPdfMode(pdfMode === "page" ? "scroll" : "page")}
            >
              {pdfMode === "page" ? "⇕ Scroll pages" : "▭ One page"}
            </button>
          </>
        )}
        <span className="ellipsis">
          {index + 1} / {items.length}
          {f.link && (
            <button className="viewer-link" title={`Open ${f.link.url} in your web browser`} onClick={() => void openUrl(f.link!.url)}>
              🔗 {f.link.label}
            </button>
          )}
          {f.skipped && <span className="badge skip-badge">skipped</span>}
          {f.version && onOtherVersion && (
            <button className="version-flip" title="Show the other version of this file (V), at the same time" onClick={flipVersion}>
              <b>{f.version.labels[f.version.showingOther ? 1 : 0]}</b> ⇄ {f.version.labels[f.version.showingOther ? 0 : 1]} (V)
            </button>
          )}
          {alt && (
            <span className="badge" title={`The site's copy won't load: shown from ${SITE_LABELS[alt.site]} (the same file)`}>
              from {SITE_LABELS[alt.site]}
            </span>
          )}
          {lower && !broken && (
            <span className="badge warn" title="The original won't load (here or on the creator's other sites): playing a lower-quality version">
              {lower.label} · lower quality
            </span>
          )}
          {f.unreachable ? (
            <span className="badge warn" title="Only Hydrus has it, and its storage and API can't be reached right now: shown from the site">
              Hydrus · not reachable right now
            </span>
          ) : f.hydrusOnly ? (
            <span className="badge ok" title="Read from Hydrus's storage">
              Hydrus
            </span>
          ) : f.localId != null || f.dest ? (
            <span className="badge ok" title={f.inHydrus ? "Also in Hydrus" : undefined}>
              {f.inHydrus ? "local · Hydrus" : "local"}
            </span>
          ) : (
            <span className="badge">streaming</span>
          )}
          {f.quality && <span className="badge warn" title="Only a lower-quality version could be downloaded">LQ {f.quality}</span>}
        </span>
        <button disabled={!next} onClick={() => next?.()}>
          {pdf && pdfPage < pdfPages ? "Page ›" : pageMove ? "Loading…" : atEnd && onArchiveExit ? "Continue ›" : atEnd && onNextPost ? "Older post ›" : "Next ›"}
        </button>
        {pageNote?.key === galleryKey && <span className="muted" role="status">{pageNote.text}</span>}
        {actions?.(index)}
        {f.localId != null && f.archiveFolder == null && <button onClick={() => api.openLocalFile(f.localId!).catch((e) => notify(String(e), "err"))}>Open</button>}
        {f.archiveFolder == null && <ShareDrag key={`${f.localId ?? ""}:${f.name}`} items={[{
          id: f.hydrusOnly || f.unreachable ? null : f.localId,
          size: f.details?.file.local?.size,
          url: f.booru?.fileUrl ?? f.details?.file.file.url ?? (f.localId == null ? f.src : null),
          page: f.booru?.url ?? f.link?.url,
        }]} />}
        {f.archiveFolder != null
          ? <button onClick={() => api.openExtractedFolder(f.archiveFolder!).catch((err) => notify(String(err), "err"))}>Open folder</button>
          : f.dest && <button onClick={() => revealItemInDir(f.dest!)}>Show in folder</button>}
        {(canDelete || canBlock) && (
          <button className="danger" title={canDelete ? "Delete from disk and blacklist" : "Blacklist without downloading"} onClick={() => void remove()}>
            {canDelete ? (f.booru || f.extracted ? "Delete and blacklist" : "Delete") : "Never download"}
          </button>
        )}
        {canDelete && (f.booru || f.extracted) && (
          <button title="Remove the local copy without blacklisting it" onClick={() => void remove(false)}>
            Delete local copy only
          </button>
        )}
        {canShowDetails && (
          <button ref={detailsButton} className={detailsMode !== "Off" ? "on" : undefined}
            aria-expanded={showInfo} onClick={cycleDetails}
            title={`File details${keys["viewer.details"] ? ` (${keys["viewer.details"]})` : ""} · ${detailsMode}${detailsMode === "Auto" ? ": hover over the right side" : ""} · Switch to ${NEXT_DETAILS[detailsMode]}`}>
            ⓘ Details: {detailsMode}
          </button>
        )}
        <button onClick={toggleFull} title="Full screen (F); ← → keep moving between files and posts">
          {isFull ? "Exit full screen" : "Full screen"}
        </button>
        <button onClick={close}>Close</button>
      </div>
    </div>,
    document.body,
  );
}

/** The shown file's details, over the right side of the viewer. */
function ViewerDetails({ item: it, index, count, onTagSearch, onTagMenuOpen, postLinks }: {
  item: ViewerItem; index: number; count: number; onTagSearch?: (tag: string) => void;
  onTagMenuOpen: (open: boolean) => void;
  postLinks?: React.ReactNode[];
}) {
  const item = it.details;
  const q = useFileDetails(item?.post);
  const d = item ? detailsFor(q.data, item.file) : undefined;
  const extracted = it.extracted;
  const member = useQuery({
    queryKey: ["extractedFileDetails", extracted?.archiveId, extracted?.relPath],
    queryFn: () => api.extractedFileDetails(extracted!.archiveId, extracted!.relPath),
    enabled: !!extracted,
    staleTime: 30_000,
    retry: false,
  });
  // The booru tags of this file: by its library file or hashes.
  const libraryId = extracted ? null : it.hashes?.libraryId ?? d?.library?.id ?? item?.file.local?.id ?? null;
  const md5 = extracted ? member.data?.md5 ?? null
    : it.hashes?.md5 ?? d?.library?.md5 ?? item?.file.sources.map((s) => s.md5).find(Boolean) ?? null;
  const sha256 = extracted ? member.data?.sha256 ?? null
    : it.hashes?.sha256 ?? d?.library?.sha256 ?? item?.file.sources.map((s) => s.sha256).find(Boolean) ?? null;
  return (
    <aside className="viewer-details" onClick={(e) => e.stopPropagation()}>
      <div className="viewer-details-head">
        <b>File {index + 1} of {count}</b>
        <span className="muted small">← → for the others</span>
      </div>
      <div className="small ellipsis" title={it.name}>
        {it.name}
      </div>
      {q.isError && <div className="err small">{String(q.error)}</div>}
      {member.isError && <div className="err small">{String(member.error)}</div>}
      {extracted ? <ExtractedFileRows name={it.name} kind={it.kind} info={member.data} loading={member.isLoading} />
        : item ? <FileDetailRows f={item.file} d={d} loading={q.isLoading} /> : <LibraryFileRows booru={it.booru} libraryId={libraryId} />}
      {!!postLinks?.length && <dl className="fd-rows">
        <div className="fd-row">
          <dt>{postLinks.length === 1 ? "Post" : "Posts"}</dt>
          <dd className="stack">{postLinks}</dd>
        </div>
      </dl>}
      <FileBooruTags libraryId={libraryId} md5={md5} sha256={sha256} onTagSearch={onTagSearch} onTagMenuOpen={onTagMenuOpen} />
    </aside>
  );
}

/** Whether a click in the viewer's stage landed on the dimmed space around
 *  the file rather than on the picture or video itself. A picture fills the
 *  stage and is letterboxed (object-fit: contain), so its drawn area is
 *  worked out from its natural size. */
function onEmptySpace(e: React.MouseEvent<HTMLElement>): boolean {
  const t = e.target as HTMLElement;
  if (t === e.currentTarget) return true;
  if (t instanceof HTMLImageElement) {
    if (!t.naturalWidth || !t.naturalHeight) return false;
    const box = t.getBoundingClientRect();
    const scale = Math.min(box.width / t.naturalWidth, box.height / t.naturalHeight);
    const w = t.naturalWidth * scale;
    const h = t.naturalHeight * scale;
    const x = box.left + (box.width - w) / 2;
    const y = box.top + (box.height - h) / 2;
    return e.clientX < x || e.clientX > x + w || e.clientY < y || e.clientY > y + h;
  }
  // The picture's frame before it has loaded (only its blurred placeholder).
  return t.classList.contains("viewer-img");
}

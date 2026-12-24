import { useEffect, useRef, useState, type CSSProperties } from "react";
import { createPortal } from "react-dom";
import { useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "react-router-dom";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type SavedGalleryFile, type SavedGallerySource, type SavedGalleryCursor } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { cachedLibraryThumb, extractedSrc, extractedThumbSrc, localSrc, localOnlyThumbSrc, viewKind } from "../lib/media";
import { appPostPath, useLinkState } from "../lib/nav";
import { useSites } from "../lib/site";
import { InfiniteSentinel } from "./InfiniteSentinel";
import { refreshLibrary } from "./CreatorMenu";
import { ExtractedFileMenu, removeExtractedFile } from "./ExtractedFileMenu";
import { MediaViewer, type ViewerItem } from "./MediaViewer";
import { FileIcon } from "./FileIcon";
import { Thumb } from "./Thumb";
import { VideoStill } from "./VideoStill";
import { notify } from "./Toasts";

const fileKey = (f: SavedGalleryFile) => JSON.stringify([f.id, f.member]);
const sourceKey = (s: SavedGallerySource) => JSON.stringify([s.site, s.service, s.creatorId, s.postId]);
const postPath = (s: SavedGallerySource) => appPostPath(s.site, s.service, s.creatorId, s.postId);
const label = (s: SavedGallerySource) => s.booruLabel ? `${s.booruLabel} · #${s.postId.slice(s.postId.lastIndexOf("-") + 1)}` : `${s.site} · ${s.service} · #${s.postId}`;

function SourceLink({ s }: { s: SavedGallerySource }) {
  return s.booruUrl
    ? <button type="button" className="link-btn" onClick={() => void openUrl(s.booruUrl!)}>{label(s)}</button>
    : <Link to={postPath(s)}>{label(s)}</Link>;
}

export function SavedSiteFilter({ site, onChange }: { site: string; onChange: (site: string) => void }) {
  const sites = useSites().data ?? [];
  return (
    <select aria-label="Saved file source" value={site} onChange={(event) => onChange(event.target.value)}>
      <option value="all">All sites</option>
      <option value="boorus">Boorus</option>
      {sites.map((s) => <option key={s.id} value={s.id}>{s.label}</option>)}
    </select>
  );
}

export function useSavedFileRefresh(key: string) {
  const qc = useQueryClient();
  const pending = useRef<number | undefined>(undefined);
  const refresh = () => {
    if (pending.current !== undefined) return;
    pending.current = window.setTimeout(() => {
      pending.current = undefined;
      void qc.invalidateQueries({ queryKey: [key] });
    }, 250);
  };
  useEffect(() => () => window.clearTimeout(pending.current), []);
  useTauriEvent("library-file-completed", refresh);
  useTauriEvent("downloads-changed", refresh);
  useTauriEvent<{ kind: string; done: boolean }>("job", (event) => {
    if (event.kind === "extract" && event.done) refresh();
  });
}

const viewable = (f: SavedGalleryFile) => ["image", "video", "audio", "pdf"].includes(viewKind(f.kind, f.name));

function viewerItem(f: SavedGalleryFile): ViewerItem {
  const b = f.sources.find((s) => s.booruUrl);
  return {
    name: f.name, dest: f.dest, kind: viewKind(f.kind, f.name),
    src: f.member ? extractedSrc(f.id, f.member) : localSrc(f.id),
    localId: f.member ? undefined : f.id,
    extracted: f.member ? { archiveId: f.id, relPath: f.member } : undefined,
    link: b?.booruUrl ? { label: label(b), url: b.booruUrl } : undefined,
    hashes: f.member ? { sha256: f.sha256 } : { libraryId: f.id },
  };
}

function SavedFileThumb({ file }: { file: SavedGalleryFile }) {
  const { id, member, kind, name, sha256 } = file;
  const fallback = <FileIcon name={name} kind={kind} />;
  if (kind === "video") return <SavedFileVideoThumb id={id} member={member} fallback={fallback} />;
  const thumb = kind === "image"
    ? member ? extractedThumbSrc(id, member) : localOnlyThumbSrc(id)
    : cachedLibraryThumb(sha256);
  return <Thumb url={thumb} direct retry={false} fallback={fallback} />;
}

function SavedFileVideoThumb({ id, member, fallback }: {
  id: number;
  member: string | null;
  fallback: React.ReactNode;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(false);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!box.current) return;
    const observer = new IntersectionObserver(([entry]) => setVisible(entry.isIntersecting));
    observer.observe(box.current);
    return () => observer.disconnect();
  }, []);
  return (
    <div className="thumb" ref={box}>
      {visible && !failed
        ? <VideoStill
            src={member ? extractedSrc(id, member) : localSrc(id)}
            libraryId={member ? undefined : id}
            extracted={member ? { archiveId: id, relPath: member } : undefined}
            localOnly
            onError={() => setFailed(true)}
          />
        : <div className="thumb-fallback">{fallback}</div>}
    </div>
  );
}

function SavedPostMenu({ x, y, sources, onOpen, onClose }: {
  x: number; y: number; sources: SavedGallerySource[];
  onOpen: (source: SavedGallerySource) => void; onClose: () => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const outside = (e: Event) => {
      if (e.target instanceof Node && !box.current?.contains(e.target)) onClose();
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    const controller = new AbortController();
    const { signal } = controller;
    window.addEventListener("pointerdown", outside, { signal });
    window.addEventListener("wheel", outside, { signal, passive: true });
    window.addEventListener("keydown", key, { signal });
    window.addEventListener("blur", onClose, { signal });
    window.addEventListener("resize", onClose, { signal });
    return () => controller.abort();
  }, [onClose]);

  useEffect(() => {
    box.current?.querySelector("button")?.focus({ preventScroll: true });
  }, []);

  return createPortal(
    <div ref={box} className="context-menu booru-file-links"
      style={{ left: Math.max(0, Math.min(x, window.innerWidth - 240)), top: Math.max(0, Math.min(y, window.innerHeight - Math.min(240, 40 + sources.length * 34))) }}
      onContextMenu={(e) => e.preventDefault()}>
      {sources.length > 1 && <div className="context-title">Open post</div>}
      {sources.map((source) => <button key={sourceKey(source)} type="button"
        onClick={() => { onClose(); onOpen(source); }}>
        {sources.length === 1 ? "Open post" : label(source)}
      </button>)}
    </div>, document.body,
  );
}

type Paging = { hasMore: boolean; loadedPages: number; fetchMore: () => Promise<number> };

export function SavedFileGrid({ files, columns, gallery }: { files: SavedGalleryFile[]; columns?: number; gallery?: Paging }) {
  const navigate = useNavigate();
  const qc = useQueryClient();
  const linkState = useLinkState();
  const [postMenu, setPostMenu] = useState<{ x: number; y: number; sources: SavedGallerySource[] }>();
  const [memberMenu, setMemberMenu] = useState<{ x: number; y: number; file: SavedGalleryFile }>();
  const [selected, setSelected] = useState<string>();
  const [snapshot, setSnapshot] = useState<SavedGalleryFile[]>();
  const items = (snapshot ?? files).filter(viewable);
  const index = items.findIndex((f) => fileKey(f) === selected);
  const openPost = (s: SavedGallerySource) => {
    if (!s.booruUrl) {
      navigate(postPath(s), { state: linkState });
      return;
    }
    const url = s.booruUrl;
    void api.booruLink(url).then((b) => {
      if (b) navigate(`/boorus?${new URLSearchParams({ q: b[1], booru: b[0] })}`, { state: linkState });
      else return openUrl(url);
    }).catch((e) => notify(String(e), "err"));
  };
  const open = (f: SavedGalleryFile) => {
    setPostMenu(undefined);
    setMemberMenu(undefined);
    if (viewable(f)) {
      if (columns) setSnapshot(files);
      setSelected(fileKey(f));
    } else if (f.sources[0]) {
      const s = f.sources[0];
      if (s.booruUrl) void openUrl(s.booruUrl);
      else navigate(postPath(s));
    }
  };
  return <>
    <div className={columns ? "saved-file-grid saved-file-recent" : "saved-file-grid"}
      style={columns ? { "--saved-cols": columns } as CSSProperties : undefined}>
      {files.map((f) => (
          <article className="saved-file-card" key={fileKey(f)}>
            <button className="saved-file-tile" type="button" title={f.name} onClick={() => open(f)}
              onContextMenu={(e) => {
                if (f.member) {
                  e.preventDefault();
                  setPostMenu(undefined);
                  setMemberMenu({ x: e.clientX, y: e.clientY, file: f });
                  return;
                }
                setMemberMenu(undefined);
                if (!f.sources.length) { setPostMenu(undefined); return; }
                e.preventDefault();
                const rect = e.currentTarget.getBoundingClientRect();
                setPostMenu({ x: e.clientX || rect.left, y: e.clientY || rect.bottom, sources: f.sources });
              }}>
              <div className="post-cover">
                <SavedFileThumb key={JSON.stringify([f.dest, f.sha256])} file={f} />
              </div>
              <span className="saved-file-name">{f.name}</span>
            </button>
            {!columns && <details>
              <summary>{f.archiveName ? `From ${f.archiveName}` : `Sources (${f.sources.length})`}</summary>
              {f.archiveName && <button type="button" className="link-btn" onClick={() => void api.openExtractedFolder(f.id)}>Open archive folder</button>}
              {f.sources.map((s) => <SourceLink key={sourceKey(s)} s={s} />)}
            </details>}
          </article>
      ))}
    </div>
    {memberMenu && <ExtractedFileMenu x={memberMenu.x} y={memberMenu.y} name={memberMenu.file.name}
      onClose={() => setMemberMenu(undefined)} onRemove={(blacklist) => {
        const f = memberMenu.file;
        if (f.member) void removeExtractedFile(qc, { archiveId: f.id, relPath: f.member }, blacklist).catch((e) => notify(String(e), "err"));
      }}>
      {memberMenu.file.sources.map((source) => <button key={sourceKey(source)} type="button" onClick={() => { setMemberMenu(undefined); openPost(source); }}>
        {memberMenu.file.sources.length === 1 ? "Open post" : label(source)}
      </button>)}
    </ExtractedFileMenu>}
    {postMenu && <SavedPostMenu {...postMenu} onOpen={openPost} onClose={() => setPostMenu(undefined)} />}
    {index >= 0 && <MediaViewer
      items={items.map(viewerItem)} index={index} onIndex={(i) => setSelected(items[i] && fileKey(items[i]))}
      onClose={() => { setSelected(undefined); setSnapshot(undefined); }} gallery={gallery}
      onDeleted={columns && !items[index]?.member ? undefined : () => {
        setSelected(undefined);
        setSnapshot(undefined);
        refreshLibrary(qc);
      }}
      postLinks={(i) => items[i]?.sources.map((s) => s.booruUrl
        ? <button key={sourceKey(s)} className="link-btn" type="button" onClick={() => openPost(s)}>{label(s)}</button>
        : <Link key={sourceKey(s)} to={postPath(s)} state={linkState}>{label(s)}</Link>)}
      actions={(i) => items[i]?.sources.map((s) => <SourceLink key={sourceKey(s)} s={s} />)}
    />}
  </>;
}

export function DownloadedFiles({ site, setSite }: { site: string; setSite: (s: string) => void }) {
  useSavedFileRefresh("savedFiles");
  const files = useInfiniteQuery({
    queryKey: ["savedFiles", site], initialPageParam: null as SavedGalleryCursor | null,
    queryFn: ({ pageParam }) => api.savedFileGallery(site, pageParam, 60),
    getNextPageParam: (page) => page.next ?? undefined,
  });
  const items = files.data?.pages.flatMap((p) => p.items) ?? [];
  return <>
    <div className="toolbar"><SavedSiteFilter site={site} onChange={setSite} /></div>
    {files.isError && <p className="error">{String(files.error)}</p>}
    {files.isPending && <p className="muted">Loading saved files…</p>}
    {files.isSuccess && !items.length && !files.hasNextPage && <p className="empty">No saved files for this source.</p>}
    {files.isFetchNextPageError && <button type="button" className="btn small"
      onClick={() => void files.fetchNextPage({ cancelRefetch: false })}>Retry loading more</button>}
    <SavedFileGrid key={site} files={items} gallery={{
      hasMore: files.hasNextPage, loadedPages: files.data?.pages.length ?? 0,
      fetchMore: async () => (await files.fetchNextPage({ cancelRefetch: false, throwOnError: true })).data?.pages.length ?? 0,
    }} />
    <InfiniteSentinel disabled={!files.hasNextPage || files.isFetching || files.isFetchNextPageError}
      version={files.data?.pages.length} rootSelector=".content"
      onVisible={() => {
        if (files.hasNextPage && !files.isFetching && !files.isFetchNextPageError) {
          void files.fetchNextPage({ cancelRefetch: false });
        }
      }} />
  </>;
}

import { useEffect, useRef, useState, type CSSProperties } from "react";
import { useInfiniteQuery, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate } from "react-router-dom";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type SavedGalleryFile, type SavedGallerySource, type SavedGalleryCursor } from "../lib/api";
import { useTauriEvent } from "../lib/events";
import { cachedLibraryThumb, extractedSrc, extractedThumbSrc, localSrc, localOnlyThumbSrc, viewKind } from "../lib/media";
import { appPostPath } from "../lib/nav";
import { useSites } from "../lib/site";
import { InfiniteSentinel } from "./InfiniteSentinel";
import { MediaViewer, type ViewerItem } from "./MediaViewer";
import { FileIcon } from "./FileIcon";
import { Thumb } from "./Thumb";

const fileKey = (f: SavedGalleryFile) => JSON.stringify([f.id, f.member]);
const sourceKey = (s: SavedGallerySource) => JSON.stringify([s.site, s.service, s.creatorId, s.postId]);
const postPath = (s: SavedGallerySource) => appPostPath(s.site, s.service, s.creatorId, s.postId);
const label = (s: SavedGallerySource) => s.booruLabel ? `${s.booruLabel} post` : `${s.site} · ${s.service} · #${s.postId}`;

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

type Paging = { hasMore: boolean; loadedPages: number; fetchMore: () => Promise<number> };

export function SavedFileGrid({ files, columns, gallery }: { files: SavedGalleryFile[]; columns?: number; gallery?: Paging }) {
  const navigate = useNavigate();
  const [selected, setSelected] = useState<string>();
  const [snapshot, setSnapshot] = useState<SavedGalleryFile[]>();
  const items = (snapshot ?? files).filter(viewable);
  const index = items.findIndex((f) => fileKey(f) === selected);
  const open = (f: SavedGalleryFile) => {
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
      {files.map((f) => {
        // Home and non-image files use an existing preview only. The full
        // library grid can make the normal on-demand local image thumbnail.
        const thumb = columns || f.kind !== "image" ? cachedLibraryThumb(f.sha256)
          : f.member ? extractedThumbSrc(f.id, f.member) : localOnlyThumbSrc(f.id);
        return (
          <article className="saved-file-card" key={fileKey(f)}>
            <button className="saved-file-tile" type="button" title={f.name} onClick={() => open(f)}>
              <Thumb url={thumb} direct retry={false} fallback={<FileIcon name={f.name} kind={f.kind} />} />
              <span className="saved-file-name">{f.name}</span>
            </button>
            {!columns && <details>
              <summary>{f.archiveName ? `From ${f.archiveName}` : `Sources (${f.sources.length})`}</summary>
              {f.archiveName && <button type="button" className="link-btn" onClick={() => void api.openExtractedFolder(f.id)}>Open archive folder</button>}
              {f.sources.map((s) => <SourceLink key={sourceKey(s)} s={s} />)}
            </details>}
          </article>
        );
      })}
    </div>
    {index >= 0 && <MediaViewer
      items={items.map(viewerItem)} index={index} onIndex={(i) => setSelected(items[i] && fileKey(items[i]))}
      onClose={() => { setSelected(undefined); setSnapshot(undefined); }} gallery={gallery}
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
    <SavedFileGrid key={site} files={items} gallery={{
      hasMore: files.hasNextPage, loadedPages: files.data?.pages.length ?? 0,
      fetchMore: async () => (await files.fetchNextPage({ cancelRefetch: false, throwOnError: true })).data?.pages.length ?? 0,
    }} />
    <InfiniteSentinel disabled={!files.hasNextPage} version={files.data?.pages.length}
      onVisible={() => {
        if (files.hasNextPage && !files.isFetchingNextPage) void files.fetchNextPage({ cancelRefetch: false });
      }} />
  </>;
}

import { useState } from "react";
import { Link } from "react-router-dom";
import { useQueries, useQueryClient } from "@tanstack/react-query";
import { api, externalHost, isArchiveName, postDisplayTitle, type BrowseFileIndex, type JobEvent, type MediaFile, type Post } from "../lib/api";
import { cachedLibraryThumb, kindFromName, localOnlyThumbSrc, localSrc, viewKind } from "../lib/media";
import { appPostPath, useLinkState } from "../lib/nav";
import { useTauriEvent } from "../lib/events";
import { FileIcon } from "./FileIcon";
import { MediaViewer, type ViewerItem } from "./MediaViewer";
import { Thumb } from "./Thumb";
import "./BrowseFilesGrid.css";

type Saved = BrowseFileIndex["saved"][number];
type Row = { key: string; post: Post; file: MediaFile; saved?: Saved; pending: boolean; warning?: string };
type Feed = { pages: readonly { items: readonly Post[] }[]; hasMore: boolean; fetchMore: () => Promise<number> };
const postKey = (p: Post, merged: boolean) => JSON.stringify([p.service, merged ? null : p.creatorId, p.id]);

function expandPost(post: Post, index: BrowseFileIndex | undefined, pending: boolean, key: string): Row[] {
  const byUrl = new Map((index?.files ?? []).map((file) => [file.url, file]));
  for (const file of post.files) {
    if (!byUrl.has(file.url)) byUrl.set(file.url, file);
  }
  const local = index?.saved ?? [];
  const used = new Set<number>();
  const rows: Row[] = [];
  for (const file of byUrl.values()) {
    const sha = file.sha256?.toLowerCase();
    const byLink = local.find((s) => s.sameSource && (s.url === file.url || s.originalUrl === file.url));
    const exact = sha ? local.find((s) => s.sha256?.toLowerCase() === sha) : undefined;
    const saved = exact ?? (byLink && (!sha || byLink.quality) ? byLink : undefined);
    const warning = !saved && byLink ? (byLink.sha256 ? "Different local copy" : "Unverified local copy") : undefined;
    if (byLink) used.add(byLink.id);
    if (saved) used.add(saved.id);
    rows.push({ key: JSON.stringify([key, file.url]), post, file, saved, pending, warning });
  }
  for (const saved of local) {
    if (!saved.sameSource || used.has(saved.id)) continue;
    const kind = isArchiveName(saved.name) ? "archive" : kindFromName(saved.name);
    const file = { name: saved.name, url: saved.url, kind, sha256: saved.sha256, size: null, width: null, height: null,
      thumbUrl: null, thumbhash: null, durationMs: null } satisfies MediaFile;
    rows.push({ key: JSON.stringify([key, saved.url]), post, file, saved, pending });
  }
  return rows;
}

function viewerItem({ file, saved, post }: Row): ViewerItem | null {
  const kind = viewKind(file.kind, file.name);
  if (!saved?.extracted && !["image", "video", "audio", "pdf"].includes(kind)) return null;
  if (!saved && (["MEGA", "Filen"].includes(externalHost(file.url) ?? "") || !/^https?:\/\//i.test(file.url))) return null;
  return {
    src: saved ? localSrc(saved.id) : file.url,
    name: saved?.quality ? saved.name : file.name,
    kind: saved?.extracted ? "archive" : kind,
    localId: saved?.id, archiveFolder: saved?.extracted ? saved.id : undefined,
    thumbhash: file.thumbhash, quality: saved?.quality, alternates: saved ? undefined : file.alternates,
    origin: { site: post.site, service: post.service, creatorId: post.creatorId, postId: post.id, sha256: file.sha256 },
    hashes: { libraryId: saved?.id, sha256: saved ? saved.sha256 : file.sha256 },
  };
}

function FilePreview({ file, saved }: Pick<Row, "file" | "saved">) {
  const [failed, setFailed] = useState<string>();
  const kind = viewKind(file.kind, file.name);
  // Providers occasionally fill a missing preview with the original URL.
  const preview = file.thumbUrl && file.thumbUrl.split(/[?#]/, 1)[0] !== file.url.split(/[?#]/, 1)[0] ? file.thumbUrl : null;
  const local = saved && (kind === "image" ? localOnlyThumbSrc(saved.id)
    : kind === "video" ? cachedLibraryThumb(saved.sha256) : undefined);
  const useLocal = !!local && local !== failed;
  return <Thumb key={useLocal ? local : preview} url={useLocal ? local : preview} direct={useLocal} retry={!useLocal}
    onError={useLocal ? () => setFailed(local) : undefined} thumbhash={file.thumbhash}
    fallback={<FileIcon name={file.name} kind={kind} />} />;
}

export function BrowseFilesGrid({ pages, hasMore, fetchMore, merged = false }: Feed & { merged?: boolean }) {
  const qc = useQueryClient();
  const linkState = useLinkState();
  const [selection, setSelection] = useState<string>();
  const seen = new Set<string>();
  const groups = pages.map(({ items }) => items.filter((p) => {
    const key = postKey(p, merged);
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  }));
  const local = useQueries({ queries: groups.map((page) => {
    const posts = page.map(({ site, service, creatorId, id: postId }) => ({ site, service, creatorId, postId }));
    return { queryKey: ["browseFileIndex", posts], queryFn: () => api.browseFileIndex(posts), enabled: posts.length > 0, staleTime: 60_000 };
  }) });
  const refresh = () => { void qc.invalidateQueries({ queryKey: ["browseFileIndex"] }); };
  useTauriEvent("download-status", refresh);
  useTauriEvent("downloads-changed", refresh);
  useTauriEvent<JobEvent>("job", (event) => { if (event.kind === "extract" && event.done) refresh(); });
  const rows = groups.flatMap((page, i) => page.flatMap((p, j) => expandPost(p, local[i].data?.[j], local[i].isPending, postKey(p, merged))));
  const playable = rows.flatMap((row) => {
    const item = viewerItem(row);
    return item ? [{ key: row.key, item }] : [];
  });
  const loaded = groups.findIndex((page, i) => page.length > 0 && local[i].isPending);
  const index = playable.findIndex((p) => p.key === selection);
  return <>
    <div className="grid posts">
      {rows.map((row) => {
        const { post, file, saved, pending, warning } = row;
        const href = appPostPath(post.site, post.service, post.creatorId, post.id);
        const source = postDisplayTitle(post);
        const cover = <>
          <FilePreview file={file} saved={saved} />
          <div className="post-badges"><span className={saved ? "badge ok" : warning ? "badge warn" : "badge"}>
            {saved?.extracted ? "Extracted" : saved ? (saved.quality ? "Saved · LQ" : "Saved") : warning ?? (pending ? "Checking…" : "Not downloaded")}
          </span></div>
        </>;
        return <article className="post-card browse-file-card" key={row.key}>
          {viewerItem(row)
            ? <button type="button" className="post-cover" aria-label={"Open " + file.name} onClick={() => setSelection(row.key)}>{cover}</button>
            : <Link className="post-cover" to={href} state={linkState} aria-label={"Open source post for " + file.name}>{cover}</Link>}
          <div className="post-meta">
            <b className="post-title" title={file.name}>{file.name}</b>
            <Link className="muted small" to={href} state={linkState} title={source}>{source}</Link>
          </div>
        </article>;
      })}
    </div>
    {!hasMore && loaded < 0 && pages.length > 0 && rows.length === 0 && <div className="muted pad">No known files in these posts.</div>}
    {index >= 0 && <MediaViewer items={playable.map((p) => p.item)} index={index}
      onIndex={(i) => setSelection(playable[i]?.key)} onClose={() => setSelection(undefined)}
      onDeleted={refresh} gallery={{ hasMore, loadedPages: loaded < 0 ? pages.length : loaded, fetchMore }} />}
  </>;
}

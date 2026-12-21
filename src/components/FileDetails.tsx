import { useState, type ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { openUrl, revealItemInDir } from "@tauri-apps/plugin-opener";
import { api, BLOCKED_FILE, BLOCKED_POST, externalHost, isArchiveName, type ExtractedDetails, type FileDetails, type LocalFile, type MediaFile, type MediaKind, type SiteId } from "../lib/api";
import { formatBytes, formatDateTime, formatDuration } from "../lib/media";
import { notify } from "./Toasts";

export interface PostKey {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
}

/** One file as the post page knows it. */
export interface DetailsFile {
  file: MediaFile;
  /** Every source of the file (site, file hosts), `file` first. */
  sources: MediaFile[];
  local?: LocalFile;
  skipReason?: string;
}

export const fileDetailsKey = (post: PostKey | null | undefined) =>
  ["fileDetails", post?.site, post?.service, post?.creatorId, post?.postId] as const;

/** The post's file details, read when asked for (and kept a while). */
export function useFileDetails(post: PostKey | null | undefined, enabled = true) {
  return useQuery({
    queryKey: fileDetailsKey(post),
    queryFn: () => api.fileDetails({ siteId: post!.site, service: post!.service, creatorId: post!.creatorId }, post!.postId),
    enabled: enabled && !!post,
    staleTime: 30_000,
  });
}

/** The details record for a file: by its own URL, any of its sources', or
 *  (for a lower-quality stand-in) the original's. */
export function detailsFor(list: FileDetails[] | undefined, f: DetailsFile): FileDetails | undefined {
  if (!list) return undefined;
  const urls = new Set(f.sources.map((s) => s.url).concat(f.file.url));
  return (
    list.find((d) => f.local && d.library?.id === f.local.id) ??
    list.find((d) => urls.has(d.url)) ??
    list.find((d) => d.library?.originalUrl && urls.has(d.library.originalUrl))
  );
}

const copy = (v: string, what: string) =>
  navigator.clipboard.writeText(v).then(
    () => notify(`${what} copied`),
    (e) => notify(String(e), "err"),
  );

/** A value that copies itself when clicked. */
function Copyable({ value, what, mono = true }: { value: string; what: string; mono?: boolean }) {
  return (
    <span className={`fd-copy${mono ? " mono" : ""}`} title={`Click to copy the ${what.toLowerCase()}`} onClick={() => void copy(value, what)}>
      {value}
    </span>
  );
}

const time = (ts: number | null | undefined) => (ts ? formatDateTime(ts) : null);
const dims = (w?: number | null, h?: number | null) => (w && h ? `${w}×${h}` : null);

function DetailRowList({ rows, loading }: { rows: [string, ReactNode][]; loading?: boolean }) {
  return (
    <dl className="fd-rows">
      {rows.map(([k, v]) => (
        <div key={k} className="fd-row">
          <dt>{k}</dt>
          <dd>{v}</dd>
        </div>
      ))}
      {loading && <div className="muted small">Reading what's stored…</div>}
    </dl>
  );
}

export function ExtractedFileRows({ name, kind, info, loading }: { name: string; kind: MediaKind; info?: ExtractedDetails; loading?: boolean }) {
  const rows: [string, ReactNode][] = [["Name", <Copyable value={name} what="Name" mono={false} />], ["Kind", kind]];
  if (info) {
    rows.unshift(["Status", <span className="fd-ok">Extracted</span>]);
    rows.push(["Size", <>{formatBytes(info.size)} <span className="muted">({info.size.toLocaleString()} bytes)</span></>]);
    const dimensions = dims(info.width, info.height);
    const duration = formatDuration(info.durationMs);
    if (dimensions) rows.push(["Dimensions", dimensions]);
    if (duration) rows.push(["Duration", duration]);
    if (info.sha256) rows.push(["Indexed SHA-256", <Copyable value={info.sha256} what="SHA-256" />]);
    if (info.md5) rows.push(["MD5", <Copyable value={info.md5} what="MD5" />]);
    rows.push(["Other saved copies", info.matchingFiles == null ? "Not indexed" : info.matchingFiles ? info.matchingFiles.toLocaleString() : "None known"]);
    rows.push(["Path", <span className="fd-url"><Copyable value={info.path} what="Path" /><button className="link small" onClick={() => void revealItemInDir(info.path).catch((e) => notify(`Could not show file in folder: ${e}`, "err"))} title="Show in its folder">📂</button></span>]);
  }
  return <DetailRowList rows={rows} loading={loading} />;
}

function statusOf(f: DetailsFile, d?: FileDetails): { text: string; tone: "ok" | "warn" | "err" | "" } {
  if (d?.library) {
    if (d.library.missingAt) return { text: `Gone from disk (noticed ${formatDateTime(d.library.missingAt)})`, tone: "err" };
    if (f.local?.hydrusOnly) return { text: "Only in Hydrus", tone: "ok" };
    return { text: d.library.quality ? `Downloaded (lower quality: ${d.library.quality})` : "Downloaded", tone: d.library.quality ? "warn" : "ok" };
  }
  if (f.local) {
    if (f.local.hydrusOnly) return { text: "Only in Hydrus", tone: f.local.unreachable ? "warn" : "ok" };
    return f.local.quality
      ? { text: `Downloaded (lower quality: ${f.local.quality})`, tone: "warn" }
      : { text: "Downloaded", tone: "ok" };
  }
  const dl = d?.download;
  if (dl) {
    if (dl.status === "failed") return { text: `Failed after ${dl.attempts} tr${dl.attempts === 1 ? "y" : "ies"}`, tone: "err" };
    if (dl.status === "active")
      return { text: `Downloading${dl.totalBytes ? ` (${Math.round((dl.doneBytes / dl.totalBytes) * 100)}%)` : ""}`, tone: "" };
    return { text: dl.status[0].toUpperCase() + dl.status.slice(1), tone: "" };
  }
  if (f.skipReason) return { text: `Skipped: ${f.skipReason}`, tone: "warn" };
  return { text: "Not downloaded", tone: "" };
}

function useArchiveRows(d: FileDetails | undefined, name: string) {
  const lib = d?.library;
  const disk = d?.disk;
  const isArchive = isArchiveName(lib?.name ?? name) || (!!disk && isArchiveName(disk.path));
  const inspect = isArchive && lib != null && disk?.exists === true && /\.zip$/i.test(disk.path);
  const summary = useQuery({
    queryKey: ["libraryArchiveSummary", lib?.id, disk?.path, disk?.size, disk?.modified],
    queryFn: () => api.libraryArchiveSummary(lib!.id),
    enabled: inspect,
    staleTime: 60_000,
    retry: false,
  });
  const rows: [string, ReactNode][] = [];
  if (isArchive && lib) {
    const data = summary.data;
    if (data) {
      rows.push(["Archive contents", `${data.files.toLocaleString()} ${data.files === 1 ? "file" : "files"} · ${data.folders.toLocaleString()} ${data.folders === 1 ? "folder" : "folders"}`]);
      rows.push(["Uncompressed size", <span title="Declared by the archive; not size on disk">{formatBytes(data.unpackedBytes)} <span className="muted">({data.unpackedBytes.toLocaleString()} bytes)</span></span>]);
    } else {
      rows.push(["Archive contents", <span className="muted">{inspect && summary.isPending ? "Reading…" : "Unavailable"}</span>]);
    }
  }
  return { isArchive, rows };
}

/** Label and value rows for one file. Rows without a value are left out. */
export function FileDetailRows({ f, d: cached, loading }: { f: DetailsFile; d?: FileDetails; loading?: boolean }) {
  // The post can learn about a completed file before this separate query.
  // Don't show a prior queue row or the previous destination in between.
  const d = f.local && cached?.library?.id !== f.local.id ? undefined : cached;
  const site = f.file;
  const lib = d?.library ?? null;
  const dl = d?.download ?? null;
  const disk = d?.disk ?? null;
  const st = statusOf(f, d);
  const siteSha = f.sources.map((s) => s.sha256).find(Boolean) ?? null;
  const localSha = lib?.sha256 ?? f.local?.sha256 ?? null;
  const shaMatch = siteSha && localSha ? siteSha.toLowerCase() === localSha.toLowerCase() : null;
  const md5 = lib?.md5 ?? f.sources.map((s) => s.md5).find(Boolean) ?? null;
  const uploaded = lib?.uploaded ?? f.sources.map((s) => s.uploaded).find(Boolean) ?? null;
  const siteSize = f.sources.map((s) => s.size).find((n) => n != null) ?? null;
  const fileSize = disk?.size ?? lib?.size ?? f.local?.size ?? null;
  const archive = useArchiveRows(d, site.name);

  const rows: [string, ReactNode][] = [];
  const add = (label: string, v: ReactNode) => {
    if (v != null && v !== false && v !== "") rows.push([label, v]);
  };
  add("Status", <span className={st.tone ? `fd-${st.tone}` : undefined}>{st.text}</span>);
  if (site.previewOnly || lib?.quality === "preview" || f.local?.quality === "preview") {
    add("Quality", <span className="fd-warn">Preview only</span>);
  }
  add("Name", <Copyable value={site.name} what="Name" mono={false} />);
  if (lib && lib.name !== site.name) add("Saved as", <Copyable value={lib.name} what="File name" mono={false} />);
  add("Kind", site.kind);
  add(
    archive.isArchive ? "Archive size" : "Size",
    siteSize != null || fileSize != null ? (
      <>
        {siteSize != null && <span title="What the site says">{formatBytes(siteSize)}</span>}
        {fileSize != null && (siteSize == null || fileSize !== siteSize) && (
          <span className={siteSize != null && lib && !lib.quality ? "fd-warn" : undefined} title="The file on disk">
            {siteSize != null ? " · on disk " : ""}
            {formatBytes(fileSize)}
          </span>
        )}
        <span className="muted"> ({(fileSize ?? siteSize)!.toLocaleString()} bytes)</span>
      </>
    ) : null,
  );
  rows.push(...archive.rows);
  const siteDims = dims(site.width, site.height);
  const fileDims = dims(lib?.width, lib?.height);
  add("Dimensions", siteDims || fileDims ? [siteDims, fileDims && fileDims !== siteDims ? `file ${fileDims}` : null].filter(Boolean).join(" · ") : null);
  add("Duration", formatDuration(lib?.durationMs ?? site.durationMs));
  add(
    "SHA-256",
    siteSha || localSha ? (
      <span className="fd-hashes">
        {localSha && <Copyable value={localSha} what="SHA-256" />}
        {siteSha && (!localSha || shaMatch === false) && (
          <span>
            <span className="muted">site: </span>
            <Copyable value={siteSha} what="Site's SHA-256" />
          </span>
        )}
        {shaMatch === true && <span className="fd-ok small">matches the site's</span>}
        {shaMatch === false && <span className="fd-err small">differs from the site's</span>}
        {!localSha && <span className="muted small">(the site's)</span>}
      </span>
    ) : null,
  );
  add("MD5", md5 && <Copyable value={md5} what="MD5" />);
  const shaChecked = time(lib?.downloadShaVerifiedAt);
  const md5Checked = time(lib?.downloadMd5VerifiedAt);
  add("Download hash check", (shaChecked || md5Checked) && (
    <span title="A saved verification for these bytes, not a fresh check of the file on disk">
      {shaChecked && shaChecked === md5Checked
        ? `SHA-256 and MD5 · ${shaChecked}`
        : [shaChecked && `SHA-256 · ${shaChecked}`, md5Checked && `MD5 · ${md5Checked}`].filter(Boolean).join(" / ")}
    </span>
  ));
  add("Uploaded", time(uploaded));
  add("Downloaded", time(lib?.completedAt));
  add("File modified", time(disk?.exists ? disk.modified : null));
  add("File created", time(disk?.exists ? disk.created : null));
  add("Last checked", time(lib?.checkedAt));
  add(
    f.sources.length > 1 ? "Sources" : "Source",
    <span className="fd-list">
      {f.sources.map((s) => (
        <span key={s.url} className="fd-url">
          <span className="badge">{externalHost(s.url) ?? "site"}</span>
          <Copyable value={s.url} what="URL" />
          <button className="link small" onClick={() => void openUrl(s.url)} title="Open in the browser">
            ↗
          </button>
        </span>
      ))}
    </span>,
  );
  if (lib?.originalUrl) add("Original", <Copyable value={lib.originalUrl} what="Original's URL" />);
  const path = disk?.path ?? lib?.dest ?? f.local?.dest;
  add(
    "Path",
    path ? (
      <span className="fd-url">
        <Copyable value={path} what="Path" />
        {disk?.exists === false ? (
          <span className="fd-err small">not on disk</span>
        ) : (
          <button className="link small" onClick={() => void revealItemInDir(path)} title="Show in its folder">
            📂
          </button>
        )}
      </span>
    ) : null,
  );
  add("Extracted to", lib?.extractedTo && lib.extractedTo !== lib.dest && <Copyable value={lib.extractedTo} what="Folder" />);
  add("Earlier version", lib?.revision && <span className="mono">{lib.revision}</span>);
  add("Hydrus", d?.hydrus.length ? d.hydrus.join(", ") : f.local?.inHydrus ? "yes" : null);
  add("Hydrus note", f.local?.hydrusNote);
  if (dl) {
    add(
      "Download",
      <span>
        {dl.status} · {dl.attempts} attempt{dl.attempts === 1 ? "" : "s"} · queued {formatDateTime(dl.createdAt)} · last change{" "}
        {formatDateTime(dl.updatedAt)}
        {dl.status !== "done" && dl.nextAttemptAt * 1000 > Date.now() ? ` · next try ${formatDateTime(dl.nextAttemptAt)}` : ""}
      </span>,
    );
    add("Error", dl.error && <span className="fd-err">{dl.error}</span>);
  }

  return <DetailRowList rows={rows} loading={loading} />;
}

/** Mount skipped previews only while the native disclosure is open. */
export function SkippedFileGroup({ files, children }: { files: readonly DetailsFile[]; children: () => ReactNode }) {
  const [open, setOpen] = useState(false);
  if (!files.length) return null;
  const blacklisted = files.filter((f) => f.skipReason === BLOCKED_FILE || f.skipReason === BLOCKED_POST).length;
  const skipped = files.length - blacklisted;
  const summary = skipped && blacklisted ? `${skipped} skipped · ${blacklisted} blacklisted`
    : `${files.length} file${files.length === 1 ? "" : "s"} ${blacklisted ? "blacklisted" : "skipped"}`;
  return <details onToggle={(e) => setOpen(e.currentTarget.open)}>
    <summary className="muted small skipped-head">{summary}</summary>
    {open && children()}
  </details>;
}

/** Every file of a post with its details, in the post's order. */
export function PostFileDetails({
  post,
  files,
  thumb,
  onOpen,
  videoPreviewKey,
}: {
  post: PostKey;
  files: DetailsFile[];
  thumb: (f: DetailsFile, i: number) => ReactNode;
  onOpen?: (i: number) => void;
  videoPreviewKey?: (f: DetailsFile, i: number) => string | undefined;
}) {
  const q = useFileDetails(post);
  const fileRow = (f: DetailsFile, i: number) => (
    <div key={f.file.url} className="fd-file">
      <button className="fd-thumb" data-post-video={videoPreviewKey?.(f, i)} onClick={() => onOpen?.(i)} title="Open in the viewer">
        {thumb(f, i)}
        <span className="fd-index">{i + 1}</span>
      </button>
      <FileDetailRows f={f} d={detailsFor(q.data, f)} loading={q.isLoading} />
    </div>
  );
  return (
    <div className="card fd-post">
      {q.isError && <div className="err small">{String(q.error)}</div>}
      {files.map((f, i) => !f.skipReason && fileRow(f, i))}
      <SkippedFileGroup key={JSON.stringify(post)} files={files.filter((f) => f.skipReason)}>
        {() => files.map((f, i) => !!f.skipReason && fileRow(f, i))}
      </SkippedFileGroup>
    </div>
  );
}

/** A booru file as the viewer knows it: the post's own data. */
export interface BooruFileInfo {
  label: string;
  postId: string;
  url: string;
  fileUrl: string | null;
  md5: string | null;
  width: number | null;
  height: number | null;
  sources: string[];
  hidden?: string | null;
}

/** A library file's details by its id, read when asked for. */
export function useLibraryFileDetails(id: number | null | undefined) {
  return useQuery({
    queryKey: ["libraryFileDetails", id],
    queryFn: () => api.libraryFileDetails(id!),
    enabled: id != null,
    staleTime: 30_000,
  });
}

/** The details rows for a file with no site post: a booru post's file and/or
 *  a library file (by id). */
export function LibraryFileRows({ booru, libraryId }: { booru?: BooruFileInfo; libraryId?: number | null }) {
  const q = useLibraryFileDetails(libraryId);
  const d = q.data ?? undefined;
  const lib = d?.library ?? null;
  const disk = d?.disk ?? null;
  const archive = useArchiveRows(d, lib?.name ?? "");
  const lookupMd5 = libraryId == null ? (booru?.md5 ?? null) : null;
  const booruPosts = useQuery({
    queryKey: ["fileBooruPosts", libraryId ?? null, lookupMd5, null],
    queryFn: () => api.fileBooruPosts(libraryId ?? null, lookupMd5, null),
    enabled: libraryId != null || !!lookupMd5,
    staleTime: 60_000,
  });
  const booruSites = useQuery({ queryKey: ["booruSites"], queryFn: api.booruSites, staleTime: Infinity });
  const postLinks = new Map<string, { label: string; url: string; md5?: string | null }>();
  if (booru) postLinks.set(booru.url, booru);
  for (const p of booruPosts.data ?? []) {
    const label = booruSites.data?.find((s) => s.key === p.booru)?.label ?? p.booru;
    postLinks.set(p.url, { label, url: p.url, md5: p.md5 });
  }
  const rows: [string, ReactNode][] = [];
  const add = (label: string, v: ReactNode) => {
    if (v != null && v !== false && v !== "") rows.push([label, v]);
  };
  const fileUrl = booru?.fileUrl ? booru.fileUrl.replace(/#.*$/, "") : null;
  const status = lib
    ? disk?.exists === false
      ? { text: "Downloaded, but not on disk", tone: "err" }
      : { text: "Downloaded", tone: "ok" }
    : booru?.hidden
      ? { text: `No file: ${booru.hidden === "level" ? "needs an account (or a higher level)" : booru.hidden}`, tone: "warn" }
      : libraryId != null && q.isLoading
        ? { text: "…", tone: "" }
        : { text: "Not downloaded", tone: "" };
  add("Status", <span className={status.tone ? `fd-${status.tone}` : undefined}>{status.text}</span>);
  if (lib) add("Saved as", <Copyable value={lib.name} what="File name" mono={false} />);
  add(
    postLinks.size === 1 ? "Booru post" : "Booru posts",
    postLinks.size > 0 ? (
      <span className="fd-list">
        {[...postLinks.values()].map((p) => (
          <span key={p.url} className="fd-url">
            <span className="badge">{p.label}</span>
            <Copyable value={p.url} what="Post URL" />
            <button className="link small" onClick={() => void openUrl(p.url)} title="Open in the browser">↗</button>
            {lib?.md5 && p.md5 && lib.md5.toLowerCase() !== p.md5.toLowerCase() && (
              <span className="fd-err small" title={`Advertised MD5: ${p.md5}`}>Different advertised MD5</span>
            )}
          </span>
        ))}
      </span>
    ) : null,
  );
  add("File URL", fileUrl && <Copyable value={fileUrl} what="File URL" />);
  const fileSize = disk?.size ?? lib?.size ?? null;
  add(archive.isArchive ? "Archive size" : "Size", fileSize != null ? <>{formatBytes(fileSize)} <span className="muted">({fileSize.toLocaleString()} bytes)</span></> : null);
  rows.push(...archive.rows);
  const postDims = dims(booru?.width, booru?.height);
  const fileDims = dims(lib?.width, lib?.height);
  add("Dimensions", postDims || fileDims ? [postDims, fileDims && fileDims !== postDims ? `file ${fileDims}` : null].filter(Boolean).join(" · ") : null);
  add("Duration", formatDuration(lib?.durationMs));
  add("SHA-256", lib?.sha256 && <Copyable value={lib.sha256} what="SHA-256" />);
  const postMd5 = booru?.md5?.toLowerCase() ?? null;
  const fileMd5 = lib?.md5?.toLowerCase() ?? null;
  add(
    "MD5",
    postMd5 || fileMd5 ? (
      <span className="fd-hashes">
        {(fileMd5 ?? postMd5) && <Copyable value={(fileMd5 ?? postMd5)!} what="MD5" />}
        {fileMd5 && postMd5 && fileMd5 !== postMd5 && (
          <span>
            <span className="muted">booru: </span>
            <Copyable value={postMd5} what="Booru's MD5" />
          </span>
        )}
        {fileMd5 && postMd5 && fileMd5 === postMd5 && <span className="fd-ok small">matches the booru's</span>}
        {fileMd5 && postMd5 && fileMd5 !== postMd5 && <span className="fd-err small">differs from the booru's</span>}
        {!fileMd5 && <span className="muted small">(the booru's)</span>}
      </span>
    ) : null,
  );
  add("Downloaded", time(lib?.completedAt));
  add("File modified", time(disk?.exists ? disk.modified : null));
  add("File created", time(disk?.exists ? disk.created : null));
  add("Last checked", time(lib?.checkedAt));
  if (booru?.sources.length)
    add(
      booru.sources.length > 1 ? "Sources" : "Source",
      <span className="fd-list">
        {booru.sources.map((u) => (
          <span key={u} className="fd-url">
            <span className="badge">{externalHost(u) ?? "link"}</span>
            <Copyable value={u} what="URL" />
            <button className="link small" onClick={() => void openUrl(u)} title="Open in the browser">
              ↗
            </button>
          </span>
        ))}
      </span>,
    );
  const path = disk?.path ?? lib?.dest;
  add(
    "Path",
    path ? (
      <span className="fd-url">
        <Copyable value={path} what="Path" />
        {disk?.exists === false ? (
          <span className="fd-err small">not on disk</span>
        ) : (
          <button className="link small" onClick={() => void revealItemInDir(path)} title="Show in its folder">
            📂
          </button>
        )}
      </span>
    ) : null,
  );
  add("Hydrus", d?.hydrus.length ? d.hydrus.join(", ") : null);
  return (
    <>
      {q.isError && <div className="err small">{String(q.error)}</div>}
      <dl className="fd-rows">
        {rows.map(([k, v]) => (
          <div key={k} className="fd-row">
            <dt>{k}</dt>
            <dd>{v}</dd>
          </div>
        ))}
      </dl>
    </>
  );
}

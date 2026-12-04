import { useEffect, useState } from "react";
import { Link } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type FilterMatch, type SiteId } from "../lib/api";
import { ask } from "../lib/ask";
import { formatBytes, localSrc } from "../lib/media";
import { SITE_LABELS } from "../lib/site";
import { FileIcon } from "./FileIcon";
import { Thumb } from "./Thumb";
import { notify } from "./Toasts";

const CASE = "(?i)";

function useDebounced<T>(value: T, ms: number): T {
  const [v, setV] = useState(value);
  useEffect(() => {
    const t = window.setTimeout(() => setV(value), ms);
    return () => window.clearTimeout(t);
  }, [value, ms]);
  return v;
}

/**
 * The creator's file filter: a regular expression on file names. Matching
 * files are skipped by every download, on every site the creator is linked
 * on. Shows what the expression catches among all the creator's files
 * before it's saved, and can delete the matching files already on disk.
 */
export function FileFilterPanel({ site, service, creatorId }: { site: SiteId; service: string; creatorId: string }) {
  const r = { siteId: site, service, creatorId };
  const qc = useQueryClient();
  const saved = useQuery({ queryKey: ["creatorFilter", site, service, creatorId], queryFn: () => api.creatorFilter(r) });
  const [text, setText] = useState<string | null>(null);
  const value = text ?? saved.data ?? "";
  const ignoreCase = value.startsWith(CASE);
  const body = ignoreCase ? value.slice(CASE.length) : value;
  const setBody = (b: string, ic = ignoreCase) => setText(b ? (ic ? CASE : "") + b : "");
  const pattern = useDebounced(value.trim(), 350);
  const preview = useQuery({
    queryKey: ["filterPreview", site, service, creatorId, pattern],
    queryFn: () => api.filterPreview(r, pattern),
    enabled: pattern.length > 0,
    retry: false,
    placeholderData: (prev) => prev,
  });
  const refresh = () => {
    qc.invalidateQueries({ queryKey: ["creatorFilter", site, service, creatorId] });
    qc.invalidateQueries({ queryKey: ["filterPreview"] });
    qc.invalidateQueries({ queryKey: ["postStates"] });
    qc.invalidateQueries({ queryKey: ["post"] });
  };
  const save = useMutation({
    mutationFn: (p: string) => api.setCreatorFilter(r, p),
    onSuccess: (res, p) => {
      setText(null);
      notify(
        p
          ? `Filter saved${res.files ? `; ${res.files} queued download${res.files === 1 ? "" : "s"} removed` : ""}`
          : "Filter removed: all files are downloaded again",
      );
      refresh();
    },
    onError: (e) => notify(String(e), "err"),
  });
  const del = useMutation({
    mutationFn: async (p: string) => {
      await api.setCreatorFilter(r, p);
      return api.deleteFilteredFiles(r, p);
    },
    onSuccess: (res) => {
      setText(null);
      notify(`Deleted ${res.files} file${res.files === 1 ? "" : "s"} (${formatBytes(res.bytes)}); the filter is saved`);
      refresh();
    },
    onError: (e) => notify(String(e), "err"),
  });

  const p = preview.data;
  const changed = value.trim() !== (saved.data ?? "");
  const stale = pattern !== value.trim();
  const incomplete = p && p.postsOnSite != null && p.postsScanned < p.postsOnSite;

  return (
    <section className="card filter-panel">
      <div className="row between gap wrap">
        <h3>File filter</h3>
        <span className="muted small">
          Files whose name matches are skipped by every download of this creator
          {p && p.sites.length > 1 ? ` (on ${p.sites.map((s) => SITE_LABELS[s]).join(", ")})` : ""}.
        </span>
      </div>
      <div className="row gap wrap">
        <input
          className="regex-input"
          placeholder={String.raw`Regular expression, e.g. \bAlt\b or \(1080\)`}
          value={body}
          onChange={(e) => setBody(e.target.value)}
          spellCheck={false}
          autoFocus
        />
        <label className="check small">
          <input type="checkbox" checked={ignoreCase} onChange={(e) => setBody(body, e.target.checked)} />
          Ignore case
        </label>
        <button className="btn primary" disabled={!changed || save.isPending || preview.isError} onClick={() => save.mutate(value.trim())}>
          {saved.data ? "Save changes" : "Save filter"}
        </button>
        {saved.data && (
          <button className="btn ghost" disabled={save.isPending} onClick={() => save.mutate("")}>
            Remove filter
          </button>
        )}
      </div>
      {saved.data && changed && (
        <div className="muted small">
          Saved: <code>{saved.data}</code>
        </div>
      )}
      {preview.isError && pattern && <div className="err small">{String(preview.error)}</div>}
      {p && pattern && !preview.isError && (
        <>
          <div className={`row between gap wrap small${stale || preview.isFetching ? " dim" : ""}`}>
            <span>
              <b>{p.matchCount.toLocaleString()}</b> of {p.filesScanned.toLocaleString()} files match, in{" "}
              {p.matchPosts.toLocaleString()} of {p.postsScanned.toLocaleString()} posts
              {p.onDisk > 0 && (
                <>
                  {" "}
                  · <b>{p.onDisk}</b> on disk ({formatBytes(p.onDiskBytes)})
                </>
              )}
            </span>
            {p.onDisk > 0 && (
              <button
                className="btn small danger"
                disabled={del.isPending || stale}
                onClick={async () => {
                  if (
                    await ask(
                      `Delete the ${p.onDisk} downloaded file${p.onDisk === 1 ? "" : "s"} (${formatBytes(p.onDiskBytes)}) matching this filter from disk?\n\nThe filter is saved too, so they won't be downloaded again. Removing the filter later allows them again.`,
                    )
                  )
                    del.mutate(pattern);
                }}
              >
                Delete {p.onDisk} matching file{p.onDisk === 1 ? "" : "s"} on disk
              </button>
            )}
          </div>
          {incomplete && (
            <div className="notice small">
              Only {p.postsScanned.toLocaleString()} of {p.postsOnSite!.toLocaleString()} posts are stored locally, so some
              files aren't in this preview (the filter still applies to them).{" "}
              <button className="link" onClick={() => api.refreshCreatorPosts(r).then(() => notify("Reading the full post list…"))}>
                Read all posts
              </button>
              , then change the filter to refresh this list. Files linked on MEGA and other hosts show once their post has
              been opened or downloaded.
            </div>
          )}
          <div className={`gallery filter-gallery${stale ? " dim" : ""}`}>
            {p.matches.map((m) => (
              <MatchTile key={`${m.site}/${m.postId}/${m.url}`} m={m} multiSite={p.sites.length > 1} />
            ))}
          </div>
          {p.matchCount > p.matches.length && (
            <div className="muted small">
              Showing the newest {p.matches.length} of {p.matchCount.toLocaleString()} matches.
            </div>
          )}
        </>
      )}
      {!pattern && (
        <div className="muted small">
          Type an expression to see which of this creator's files it catches. It's a regular expression (Rust syntax)
          matched against each file name, anywhere in the name. For catbox links, whose names are made up, the text of the
          post's link is matched too.
        </div>
      )}
    </section>
  );
}

function Highlight({ text, hit }: { text: string; hit: [number, number] }) {
  const chars = Array.from(text);
  return (
    <>
      {chars.slice(0, hit[0]).join("")}
      <mark>{chars.slice(hit[0], hit[1]).join("")}</mark>
      {chars.slice(hit[1]).join("")}
    </>
  );
}

function MatchTile({ m, multiSite }: { m: FilterMatch; multiSite: boolean }) {
  const local = m.libraryId != null ? localSrc(m.libraryId) : null;
  const icon = <FileIcon name={m.name} kind={m.kind} />;
  const picture = m.thumbUrl ? (
    <Thumb url={m.thumbUrl} thumbhash={m.thumbhash} fallback={icon} />
  ) : local && m.kind === "image" ? (
    <Thumb url={local} direct thumbhash={m.thumbhash} fallback={icon} />
  ) : local && m.kind === "video" ? (
    <div className="thumb">
      <video src={`${local}#t=1`} preload="metadata" muted playsInline />
    </div>
  ) : (
    <Thumb url={null} thumbhash={m.thumbhash} fallback={icon} />
  );
  return (
    <Link
      className={`gallery-item kind-${m.kind}`}
      to={`/p/${m.site}/${m.service}/${encodeURIComponent(m.creatorId)}/${encodeURIComponent(m.postId)}`}
      title={`${m.postTitle}\n${m.name}`}
    >
      {picture}
      {m.libraryId != null && <span className="badge ok local-badge">on disk</span>}
      {multiSite && <span className="badge host-badge">{SITE_LABELS[m.site]}</span>}
      <div className="gallery-caption">
        <span className="ellipsis">{m.label ? m.name : <Highlight text={m.name} hit={m.hit} />}</span>
        {m.label && (
          <span className="ellipsis small">
            link: <Highlight text={m.label} hit={m.hit} />
          </span>
        )}
        <span className="muted small ellipsis">
          {m.postTitle}
          {m.size ? ` · ${formatBytes(m.size)}` : ""}
        </span>
      </div>
    </Link>
  );
}

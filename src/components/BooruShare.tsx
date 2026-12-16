import { useEffect, useRef, useState } from "react";
import { useIsMutating, useMutation, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import { api, type BooruPackInfo, type BooruShareProgress, type BooruShareStatus } from "../lib/api";
import { formatBytes, formatRelative } from "../lib/media";
import { notify } from "./Toasts";
import { useStatusSnapshot } from "../lib/status";
import { StatusJobs } from "./StatusPanel";

const exportKey = ["exportBooruCache"];
const statusKey = ["booruShare"];
// Round up a measured fresh V2 import (~1 KB per post). This is a budget,
// not a size guarantee; the local layout, tag counts and overlap vary.
const DATABASE_BYTES_PER_MILLION_POSTS = 1024 ** 3;

function estimatePendingDatabaseBytes(pack: BooruPackInfo, installed: ReadonlySet<string>) {
  // Local row counts do not say which published IDs are installed.
  const pending = new Map(pack.files.filter((f) => !installed.has(f.file)).map((f) => [f.file, f.posts]));
  const posts = [...pending.values()].reduce((sum, count) => sum + count, 0);
  return Math.ceil(posts * DATABASE_BYTES_PER_MILLION_POSTS / 1_000_000);
}

function PendingDatabaseSpace({ pack, installed }: { pack: BooruPackInfo; installed: ReadonlySet<string> }) {
  const bytes = estimatePendingDatabaseBytes(pack, installed);
  return bytes > 0 ? (
    <span title="Rough added database space if the remaining posts are new to you. Temporary import space is extra.">
      {" · ~"}{formatBytes(bytes)} DB space
    </span>
  ) : null;
}

function refresh(qc: QueryClient) {
  return Promise.all([
    qc.invalidateQueries({ queryKey: statusKey }),
    qc.invalidateQueries({ queryKey: ["booruFill"] }),
    qc.invalidateQueries({ queryKey: ["booruStats"] }),
  ]);
}

function MediaCounts({ pack }: { pack: BooruPackInfo }) {
  const c = pack.mediaCounts;
  if (!c) return null;
  const parts = [
    [c.images, c.images === 1 ? "image" : "images"],
    [c.videos, c.videos === 1 ? "video" : "videos"],
    [c.gifs, c.gifs === 1 ? "GIF" : "GIFs"],
    [c.unknown, "unknown"],
  ] as const;
  return (
    <div className="muted" title="Estimated from original file extensions. Unknown means the original could not be classified.">
      {parts.filter(([count]) => count > 0).map(([count, unit]) => `${count.toLocaleString()} ${unit}`).join(" · ")}
    </div>
  );
}

function InSync() {
  return <span className="booru-share-current" title="All files in this published cache match an import or your last export."><span aria-hidden="true">✓</span> In sync</span>;
}

function PackProgress({ label, progress }: { label: string; progress?: BooruShareProgress }) {
  const importing = progress?.phase === "importing";
  const total = progress?.total ?? 0;
  const done = Math.min(progress?.done ?? 0, total);
  const bytes = total > 0 ? `${formatBytes(done)} / ${formatBytes(total)} downloaded` : "";
  const phase = !progress || !total ? "Preparing…" : importing ? "Importing…" : "Downloading…";
  return (
    <div className="booru-share-progress">
      <progress
        aria-label={`${label} cache progress`}
        aria-valuetext={[phase, bytes].filter(Boolean).join(" ")}
        max={total || 1}
        value={total > 0 && !(importing && done === total) ? done : undefined}
      />
      <div className="small muted">{phase}{bytes && ` · ${bytes}`}</div>
    </div>
  );
}

/**
 * Settings → Boorus: the shared booru cache. Someone who filled their cache
 * exports it (one set of files for both per-booru and all-booru downloads) to
 * the repository's booru-cache folder; everyone else downloads the packs
 * here instead of paging through the boorus themselves.
 */
export function BooruShare() {
  const qc = useQueryClient();
  const [exportSite, setExportSite] = useState("");
  const st = useQuery({
    queryKey: statusKey,
    queryFn: api.booruShareStatus,
    staleTime: 10 * 60_000,
    refetchInterval: (query) => (query.state.data?.followed?.length || query.state.data?.lastExport) ? 10 * 60_000 : false,
  });
  const progress = useQuery({
    queryKey: ["booruShareProgress"],
    queryFn: api.booruShareProgress,
    refetchInterval: 750,
    retry: false,
  }).data;
  const dl = useMutation({
    mutationFn: api.downloadBooruPack,
    onSuccess: async (n) => {
      notify(`Shared booru cache: ${n.toLocaleString()} new posts added`);
      await refresh(qc);
    },
    onError: (e) => {
      notify(String(e), "err");
      // A failed pack may still have imported some shards.
      void refresh(qc);
    },
  });
  const offline = useMutation({
    mutationFn: async () => {
      const file = await open({
        title: "Import Booru cache archives",
        multiple: true,
        filters: [{ name: "V2 Booru cache archive", extensions: ["7z"] }],
      });
      return file?.length ? api.importBooruPacks(file) : null;
    },
    onSuccess: (result) => {
      if (!result) return;
      const problems = [result.failures.length > 0 && `${result.failures.length} rejected`, result.skipped > 0 && `${result.skipped} skipped for update`].filter(Boolean);
      notify(`Offline Booru cache: ${result.added.toLocaleString()} new posts from ${result.imported} archives${problems.length ? ` · ${problems.join(" · ")}` : ""}`,
        problems.length ? "err" : undefined);
      void qc.invalidateQueries({ queryKey: ["booruFill"] });
      void qc.invalidateQueries({ queryKey: ["booruStats"] });
    },
    onError: (e) => notify(String(e), "err"),
  });
  const wasBusy = useRef(false);
  useEffect(() => {
    if (progress === null && wasBusy.current && !dl.isPending) void refresh(qc);
    wasBusy.current = !!progress && progress.phase !== "local";
  }, [progress, dl.isPending, qc]);
  const follow = useMutation({
    mutationFn: ({ booru, followed }: { booru: string; followed: boolean }) => api.setBooruPackFollowed(booru, followed),
    onSuccess: (_, { booru, followed }) => qc.setQueryData<BooruShareStatus>(statusKey, (current) => {
      if (!current) return current;
      const sites = new Set(current.followed);
      if (followed) sites.add(booru);
      else sites.delete(booru);
      return { ...current, followed: [...sites] };
    }),
    onError: (e) => notify(String(e), "err"),
  });
  const busy = progress != null || dl.isPending || offline.isPending;
  const showing = progress && progress.phase !== "local" ? progress.booru : dl.isPending ? dl.variables : undefined;
  const exporting = useIsMutating({ mutationKey: exportKey }) > 0;
  const snapshot = useStatusSnapshot(exporting).data;
  const exportJobs = exporting ? snapshot?.jobs.filter((j) => j.kind === "booru-export") ?? [] : [];
  const exp = useMutation({
    mutationKey: exportKey,
    mutationFn: async (booru: string | null) => {
      const dir = await open({ directory: true, title: "The booru-cache folder of your StashDDL checkout" });
      if (!dir || Array.isArray(dir)) return null;
      notify("Exporting the booru cache…");
      return api.exportBooruCache(dir, booru);
    },
    onSuccess: async (m, booru) => {
      if (!m) return;
      const all = m.packs.find((p) => p.booru === booru);
      const bytes = all?.files.reduce((a, f) => a + f.bytes, 0) ?? 0;
      const files = all?.files.length ?? 0;
      notify(`Exported ${all?.posts.toLocaleString() ?? 0} posts in ${files} file${files === 1 ? "" : "s"} (${formatBytes(bytes)} total)`);
      await refresh(qc);
    },
    onError: (e) => {
      notify(String(e), "err");
      void st.refetch();
    },
  });
  const s = st.data;
  const m = s?.manifest;
  const manifestError = s?.error || (st.error ? String(st.error) : null);
  const size = (p: BooruPackInfo) => p.files.reduce((a, f) => a + f.bytes, 0);
  const installed = new Set(s?.installed);
  const have = (p: BooruPackInfo) => p.files.length > 0 && p.files.every((f) => installed.has(f.file));
  const remaining = (p: BooruPackInfo) => p.files.filter((f) => !installed.has(f.file)).reduce((a, f) => a + f.bytes, 0);
  const local = (p: BooruPackInfo) =>
    p.booru ? (s?.local[p.booru] ?? 0) : Object.values(s?.local ?? {}).reduce((a, n) => a + n, 0);
  const all = m?.packs.find((p) => p.booru == null);
  const missing = all ? Math.max(0, all.posts - local(all)) : 0;
  const lastExportSite = s?.lastExportBooru ? m?.packs.find((p) => p.booru === s.lastExportBooru) : all;
  const needsMerge = !!s?.lastExport && !manifestError && !!lastExportSite?.files.some((f) => !installed.has(f.file));
  const estimatedDbBytes = all ? estimatePendingDatabaseBytes(all, installed) : 0;
  return (
    <div className="booru-share">
      <h3>Shared cache</h3>
      <p className="small muted">
        Posts, MD5s and tags others have cached, to download instead of paging through the boorus yourself. Adding a pack
        only fills in what's missing here. Follow a booru to download new cache files automatically when the network is on.
      </p>
      <div className="row gap">
        <button className="btn small" disabled={busy} onClick={() => offline.mutate()}>
          {offline.isPending || progress?.phase === "local" ? "Importing…" : "Import .7z offline…"}
        </button>
        <span className="small muted">Use a V2 archive you trust. Adds metadata only, without following or marking a published pack in sync.</span>
      </div>
      {progress?.phase === "local" && progress.total > 0 && (
        <div className="small muted">
          <progress aria-label="Offline cache archive import" value={progress.done} max={progress.total} />
          {" "}Archive {progress.done + 1} of {progress.total}
        </div>
      )}
      {offline.data && offline.data.failures.length > 0 && (
        <details className="small">
          <summary>{offline.data.failures.length} archive{offline.data.failures.length === 1 ? "" : "s"} could not be imported</summary>
          <ul>{offline.data.failures.map((failure, i) => <li key={i}>{failure.file}: {failure.error}</li>)}</ul>
        </details>
      )}
      {st.isLoading && <div className="small muted">Checking what's published…</div>}
      {manifestError && <div className="small muted">{manifestError}</div>}
      {m && all && (
        <>
          <div className={`small booru-share-summary${missing > 10_000 && !have(all) ? " notice" : ""}`}>
            <div>
              Published {formatRelative(m.exported)}: {all.posts.toLocaleString()} posts on {m.packs.length - 1} boorus (
              {formatBytes(size(all))}).{" "}
              {!have(all) && (missing > 0
                ? `About ${missing.toLocaleString()} more than you have.`
                : "You have about as many already.")}
              <MediaCounts pack={all} />
            </div>
            {showing === null ? <PackProgress label="Every booru" progress={progress ?? undefined} /> : manifestError ? (
              <span className="muted">Sync not verified</span>
            ) : have(all) ? (
              <InSync />
            ) : (
              <button className="btn small" disabled={busy || all.files.length === 0} onClick={() => dl.mutate(null)}>
                Add every booru ({formatBytes(remaining(all))})
              </button>
            )}
          </div>
          {!!s?.lastExport && !manifestError && (
            <div className={`small booru-share-summary${needsMerge ? " notice" : ""}`} role="status">
              <div>
                <strong>Last export:</strong> {new Date(s.lastExport * 1000).toLocaleString()}
                {s.lastExportBooru && ` (${lastExportSite?.label ?? s.lastExportBooru})`}.
                {s.publishedNotInExport === 0 && s.exportNotPublished === 0 ? " Matches the published archive hashes." : (
                  <>
                    {s.publishedNotInExport > 0 && ` ${s.publishedNotInExport.toLocaleString()} published archive${s.publishedNotInExport === 1 ? " differs" : "s differ"} from your last export.`}
                    {s.exportNotPublished > 0 && ` ${s.exportNotPublished.toLocaleString()} archive${s.exportNotPublished === 1 ? " from your export isn’t" : "s from your export aren’t"} in the published manifest.`}
                  </>
                )}
                {needsMerge && " Import the missing published files before exporting again to keep their posts in your next export."}
              </div>
            </div>
          )}
          {estimatedDbBytes > 0 && (
            <p className="small warn-text">
              <strong>Disk space:</strong> Allow roughly {formatBytes(estimatedDbBytes)} of added database space if all remaining posts
              are new to you, plus temporary import space. Actual growth depends on tags and how much you already have.
            </p>
          )}
          <details open>
            <summary className="small muted">One booru at a time</summary>
            <table className="table small booru-share-table">
              <thead>
                <tr><th scope="col">Booru</th><th scope="col">Published cache</th><th scope="col">Status</th><th scope="col">Follow</th></tr>
              </thead>
              <tbody>
                {m.packs
                  .filter((p): p is BooruPackInfo & { booru: string } => p.booru != null)
                  .map((p) => (
                    <tr key={p.booru}>
                      <th scope="row">{p.label}</th>
                      <td className="muted">
                        {p.posts.toLocaleString()} posts · {formatBytes(size(p))} · {local(p).toLocaleString()} here
                        <PendingDatabaseSpace pack={p} installed={installed} />
                        <MediaCounts pack={p} />
                      </td>
                      <td>
                        {showing === p.booru ? <PackProgress label={p.label} progress={progress ?? undefined} /> : manifestError ? (
                          <span className="muted">Sync not verified</span>
                        ) : have(p) ? (
                          <InSync />
                        ) : (
                          <button
                            className="btn small"
                            aria-label={`${p.files.some((f) => installed.has(f.file)) ? "Update" : "Add"} ${p.label} cache`}
                            disabled={busy || p.files.length === 0}
                            onClick={() => dl.mutate(p.booru)}
                          >
                            {p.files.some((f) => installed.has(f.file)) ? "Update" : "Add"}
                          </button>
                        )}
                      </td>
                      <td>
                        <input
                          type="checkbox"
                          aria-label={`Follow ${p.label} cache`}
                          title={`Keep the ${p.label} cache up to date`}
                          checked={follow.isPending && follow.variables.booru === p.booru
                            ? follow.variables.followed
                            : (s?.followed?.includes(p.booru) ?? false)}
                          disabled={follow.isPending}
                          onChange={(e) => follow.mutate({ booru: p.booru, followed: e.target.checked })}
                        />
                      </td>
                    </tr>
                  ))}
              </tbody>
            </table>
          </details>
        </>
      )}
      <div className="row gap">
        <button className="btn small" onClick={() => st.refetch()} disabled={st.isFetching}>
          Check again
        </button>
        <select aria-label="Shared cache export scope" value={exportSite} disabled={exporting} onChange={(e) => setExportSite(e.target.value)}>
          <option value="">All cached sites (new manifest)</option>
          {Object.entries(s?.local ?? {}).filter(([, count]) => count > 0).sort(([a], [b]) => a.localeCompare(b)).map(([key]) => (
            <option key={key} value={key}>{m?.packs.find((p) => p.booru === key)?.label ?? key} only (contribution)</option>
          ))}
        </select>
        <button
          className="btn small"
          disabled={exporting}
          title={exportSite
            ? "Reads the latest published manifest, replaces only this site, and keeps the other sites’ entries."
            : "Writes a fresh manifest from all locally cached sites. Pick the same folder later to reuse unchanged files."}
          onClick={() => exp.mutate(exportSite || null)}
        >
          {exporting ? "Exporting…" : exportSite ? "Export contribution…" : needsMerge ? "Export without merging…" : "Export for sharing…"}
        </button>
      </div>
      {exportSite && <p className="small muted">Uses the latest published manifest and writes this site’s archives only. Other sites’ published files stay in the manifest and should not be deleted from the repository.</p>}
      <StatusJobs jobs={exportJobs} />
    </div>
  );
}

import { useEffect, useRef } from "react";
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
  return <span className="booru-share-current" title="All files in this published cache have been imported."><span aria-hidden="true">✓</span> In sync</span>;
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
  const st = useQuery({
    queryKey: statusKey,
    queryFn: api.booruShareStatus,
    staleTime: 10 * 60_000,
    refetchInterval: (query) => query.state.data?.followed?.length ? 10 * 60_000 : false,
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
  const wasBusy = useRef(false);
  useEffect(() => {
    if (progress === null && wasBusy.current && !dl.isPending) void refresh(qc);
    wasBusy.current = !!progress;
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
  const busy = progress != null || dl.isPending;
  const showing = progress ? progress.booru : dl.isPending ? dl.variables : undefined;
  const exporting = useIsMutating({ mutationKey: exportKey }) > 0;
  const snapshot = useStatusSnapshot(exporting).data;
  const exportJobs = exporting ? snapshot?.jobs.filter((j) => j.kind === "booru-export") ?? [] : [];
  const exp = useMutation({
    mutationKey: exportKey,
    mutationFn: async () => {
      const dir = await open({ directory: true, title: "The booru-cache folder of your StashDDL checkout" });
      if (!dir || Array.isArray(dir)) return null;
      notify("Exporting the booru cache…");
      return api.exportBooruCache(dir);
    },
    onSuccess: (m) => {
      if (!m) return;
      const all = m.packs.find((p) => p.booru == null);
      const bytes = all?.files.reduce((a, f) => a + f.bytes, 0) ?? 0;
      const files = all?.files.length ?? 0;
      notify(`Exported ${all?.posts.toLocaleString() ?? 0} posts in ${files} file${files === 1 ? "" : "s"} (${formatBytes(bytes)} total)`);
    },
    onError: (e) => notify(String(e), "err"),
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
  // Local row counts do not say which published IDs are installed.
  const uninstalled = new Map(all?.files.filter((f) => !installed.has(f.file)).map((f) => [f.file, f.posts]));
  const pendingPosts = [...uninstalled.values()].reduce((sum, posts) => sum + posts, 0);
  const estimatedDbBytes = Math.ceil(pendingPosts * DATABASE_BYTES_PER_MILLION_POSTS / 1_000_000);
  return (
    <div className="booru-share">
      <h3>Shared cache</h3>
      <p className="small muted">
        Posts, MD5s and tags others have cached, to download instead of paging through the boorus yourself. Adding a pack
        only fills in what's missing here. Follow a booru to download new cache files automatically when the network is on.
      </p>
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
        <button
          className="btn small"
          disabled={exporting}
          title="Writes manifest-v2.json and cache files. Pick the same folder on later exports to reuse unchanged files. Older packs are left alone."
          onClick={() => exp.mutate()}
        >
          {exporting ? "Exporting…" : "Export for sharing…"}
        </button>
      </div>
      <StatusJobs jobs={exportJobs} />
    </div>
  );
}

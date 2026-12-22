import { useEffect, useRef, useState, type ReactNode } from "react";
import { useIsMutating, useMutation, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type BooruArchiveCleanup, type BooruKey, type BooruHashCounts, type BooruPackInfo, type BooruShareProgress, type BooruShareStatus } from "../lib/api";
import { ask } from "../lib/ask";
import { formatBytes, formatRelative } from "../lib/media";
import { notify } from "./Toasts";
import { useStatusSnapshot } from "../lib/status";
import { usePersistent } from "../lib/usePersistent";
import { StatusJobs } from "./StatusPanel";

const exportKey = ["exportBooruCache"];
const statusKey = ["booruShare"];
const statsKey = ["booruCacheStats"];

function number(value?: number) {
  return value == null ? "—" : value.toLocaleString();
}

function SummaryCard({ title, posts, hashes, children }: {
  title: string; posts?: number; hashes?: BooruHashCounts | null; children: ReactNode;
}) {
  return (
    <article className="booru-cache-stat">
      <h3>{title}</h3>
      <dl>
        <div><dt>Cached posts</dt><dd>{number(posts)}</dd></div>
        <div><dt>Unique files <small>by MD5</small></dt><dd>{number(hashes?.uniqueFiles)}</dd></div>
      </dl>
      {hashes && <p className="small muted">{number(hashes.postsWithoutMd5)} {hashes.postsWithoutMd5 === 1 ? "post" : "posts"} without a usable MD5</p>}
      {children}
    </article>
  );
}
const archiveReviewPreference = "booru-review-archives-after-export";
type ArchiveCleanupMode = "off" | "review" | "auto";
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
    <div className="muted" title="Media types counted per post, not per unique file. Unknown means the original could not be classified.">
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
export function BooruShare({ label }: { label: (site: BooruKey) => string }) {
  const qc = useQueryClient();
  const [exportSite, setExportSite] = useState("");
  const [selectedContributions, setSelectedContributions] = useState<string[] | null>(null);
  const [automaticContributions, setAutomaticContributions] = useState<boolean | null>(null);
  const submissionToken = useQuery({ queryKey: ["cacheSubmissionTokenSaved"], queryFn: api.cacheSubmissionTokenSaved });
  const queue = useQuery({
    queryKey: ["booruContributionQueue"], queryFn: api.contributionQueueStatus,
    refetchInterval: 2000,
  });
  const queued = queue.data;
  const contributionSites = selectedContributions ?? queued?.sites ?? [];
  const automatic = automaticContributions ?? queued?.automatic ?? false;
  const sharing = !!queued && (!!queued.remaining.length || !!queued.pending);
  const [shareOpen, setShareOpen] = usePersistent("booru-share-contributions-open", false);
  useEffect(() => { if (sharing) setShareOpen(true); }, [sharing, setShareOpen]);
  const configure = useMutation({
    mutationFn: () => api.configureContributionQueue(contributionSites, automatic),
    onSuccess: () => {
      setSelectedContributions(null);
      setAutomaticContributions(null);
      void queue.refetch();
      notify("Cache contribution queue started.");
    },
    onError: (e) => notify(String(e), "err"),
  });
  const pauseQueue = useMutation({
    mutationFn: api.setContributionQueuePaused,
    onSuccess: () => void queue.refetch(),
    onError: (e) => notify(String(e), "err"),
  });
  const stopQueue = useMutation({
    mutationFn: api.stopContributionQueue,
    onSuccess: () => {
      setSelectedContributions(null);
      setAutomaticContributions(null);
      void queue.refetch();
    },
    onError: (e) => notify(String(e), "err"),
  });
  const [perBooruOpen, setPerBooruOpen] = usePersistent("booru-share-per-booru-open", true);
  const [cleanupMode, setCleanupMode] = useState<ArchiveCleanupMode>(() => {
    const saved = localStorage.getItem(archiveReviewPreference);
    return saved === "auto" ? "auto" : saved === "review" || saved === "1" ? "review" : "off";
  });
  const [review, setReview] = useState<(BooruArchiveCleanup & { dir: string }) | null>(null);
  const lastFolder = useRef<string | undefined>(undefined);
  const st = useQuery({
    queryKey: statusKey,
    queryFn: api.booruShareStatus,
    staleTime: 10 * 60_000,
    refetchInterval: (query) => (query.state.data?.followed?.length || query.state.data?.lastExport) ? 10 * 60_000 : false,
  });
  const stats = useQuery({
    queryKey: statsKey, queryFn: api.booruCacheStats, staleTime: Infinity,
    refetchInterval: (query) => query.state.data?.live ? 10_000 : false,
  });
  const recount = useMutation({
    mutationFn: api.recountBooruCacheStats,
    onSuccess: async (counts) => {
      await qc.cancelQueries({ queryKey: statsKey });
      qc.setQueryData(statsKey, counts);
    },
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
  const snapshot = useStatusSnapshot(exporting || sharing || recount.isPending).data;
  const countJob = recount.isPending ? snapshot?.jobs.find((j) => j.kind === "booru-cache-stats") : undefined;
  const exportJobs = exporting || sharing ? snapshot?.jobs.filter((j) => j.kind === "booru-export" || j.kind === "booru-contribution") ?? [] : [];
  const cleanup = useMutation({
    mutationFn: async (args: { dir?: string; approved?: string[]; automatically?: boolean }) => {
      const dir = args.dir ?? await open({ directory: true, defaultPath: lastFolder.current, title: "Select a Booru cache export folder" });
      if (!dir || Array.isArray(dir)) return;
      let approved = args.approved;
      if (!approved) {
        setReview(null);
        const preview = await api.cleanBooruExportArchives(dir, null);
        if (!preview.files.length) {
          if (!args.automatically) notify("No obsolete archives in that export folder");
          return;
        }
        if (!args.automatically) {
          setReview({ ...preview, dir });
          return;
        }
        approved = preview.files;
      }
      const result = await api.cleanBooruExportArchives(dir, approved);
      setReview(null);
      notify(`Removed ${result.files.length.toLocaleString()} obsolete archive${result.files.length === 1 ? "" : "s"} (${formatBytes(result.bytes)})${result.skipped ? `; left ${result.skipped} untouched` : ""}`);
    },
    onError: (e) => {
      setReview(null);
      notify(String(e), "err");
    },
  });
  const exp = useMutation({
    mutationKey: exportKey,
    mutationFn: async ({ booru, mode }: { booru: string | null; mode: ArchiveCleanupMode }) => {
      const dir = await open({ directory: true, title: "Choose a folder for your Booru cache export" });
      if (!dir || Array.isArray(dir)) return null;
      setReview(null);
      lastFolder.current = dir;
      notify("Exporting the booru cache…");
      const manifest = await api.exportBooruCache(dir, booru);
      return { manifest, dir, mode };
    },
    onSuccess: async (exported, { booru }) => {
      if (!exported) return;
      const all = exported.manifest.packs.find((p) => p.booru === booru);
      const bytes = all?.files.reduce((a, f) => a + f.bytes, 0) ?? 0;
      const files = all?.files.length ?? 0;
      notify(`Exported ${all?.posts.toLocaleString() ?? 0} posts in ${files} file${files === 1 ? "" : "s"} (${formatBytes(bytes)} total)`);
      if (exported.mode !== "off") cleanup.mutate({ dir: exported.dir, automatically: exported.mode === "auto" });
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
  const all = m?.packs.find((p) => p.booru == null);
  const published = new Map(m?.packs.flatMap((p) => p.booru == null ? [] : [[p.booru, p] as const]));
  const shareSites = (s?.localSites ?? []).filter((site) => published.has(site) && /^[a-z0-9]{1,32}$/.test(site));
  const local = stats.data;
  const names = [...new Set([...published.keys(), ...(s?.localSites ?? []), ...Object.keys(local?.sites ?? {})])]
    .sort((a, b) => (published.get(a)?.label ?? label(a)).localeCompare(published.get(b)?.label ?? label(b)));
  const lastExportSite = s?.lastExportBooru ? m?.packs.find((p) => p.booru === s.lastExportBooru) : all;
  const needsMerge = !!s?.lastExport && !manifestError && !!lastExportSite?.files.some((f) => !installed.has(f.file));
  const estimatedDbBytes = all ? estimatePendingDatabaseBytes(all, installed) : 0;
  return (
    <div className="booru-share">
      <div className="booru-cache-stat-grid">
        <SummaryCard title="Your cache" posts={local?.total.posts} hashes={local?.total.hashes}>
          <div className="row gap wrap small">
            <button type="button" className="btn small" disabled={recount.isPending || busy || exporting}
              onClick={() => recount.mutate()}>
              {recount.isPending ? "Counting…" : local ? "Recount local cache" : "Count local cache"}
            </button>
            <span className="muted">{local
              ? `${local.live ? "Live · last full count" : "Counted"} ${formatRelative(local.countedAt)}`
              : stats.isLoading ? "Loading saved counts…" : "No saved count yet"}</span>
          </div>
          {recount.isPending && (
            <div className="booru-share-progress">
              <progress aria-label="Counting local Booru cache" />
              <div className="small muted" role="status">
                {countJob?.detail || "Starting local count"}
                {!!countJob?.done && ` · ${number(countJob.done)} posts counted`}
              </div>
            </div>
          )}
          {(recount.isError || stats.isError) && <p className="small err" role="alert">{String(recount.error ?? stats.error)}</p>}
        </SummaryCard>
        <SummaryCard title="Published shared cache" posts={all?.posts} hashes={all?.hashCounts}>
          <p className="small muted">{m && all
            ? `Published ${formatRelative(m.exported)} · ${published.size} sites · ${formatBytes(size(all))} compressed`
            : st.isLoading ? "Checking what’s published…" : "Published stats unavailable"}</p>
          {all && !all.hashCounts && <p className="small muted">This manifest doesn’t report a unique-file total.</p>}
          {all && <MediaCounts pack={all} />}
          <div className="row gap wrap small">
            <button type="button" className="btn small" onClick={() => st.refetch()} disabled={st.isFetching}>Check for updates</button>
            {all && !manifestError && (showing === null ? <PackProgress label="Every booru" progress={progress ?? undefined} /> : have(all)
              ? <InSync />
              : <button type="button" className="btn small" disabled={busy || !all.files.length}
                  onClick={() => dl.mutate(null)}>Add every booru ({formatBytes(remaining(all))})</button>)}
          </div>
          {manifestError && <p className="small muted" role="status">{manifestError}</p>}
        </SummaryCard>
      </div>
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
      {m && all && (
        <>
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
        </>
      )}
      {(local || all || names.length > 0) && (
        <details open={perBooruOpen} onToggle={(e) => setPerBooruOpen(e.currentTarget.open)}>
          <summary>Per-site breakdown</summary>
          <p className="small muted">Unique counts use advertised MD5s, not downloaded bytes. A local file shared across sites is counted once in your overall total.</p>
          <div className="booru-cache-table-scroll">
            <table className="table small booru-share-table booru-cache-table">
              <thead>
                <tr><th scope="col" rowSpan={2}>Site</th><th scope="colgroup" colSpan={2}>Your cache</th>
                  <th scope="colgroup" colSpan={2}>Published cache</th><th scope="col" rowSpan={2}>Pack</th><th scope="col" rowSpan={2}>Follow</th></tr>
                <tr><th scope="col">Posts</th><th scope="col">Unique files</th><th scope="col">Posts</th><th scope="col">Unique files</th></tr>
              </thead>
              <tbody>
                <tr>
                  <th scope="row">Everything</th>
                  <td className="figure">{number(local?.total.posts)}</td>
                  <td className="figure">
                    {number(local?.total.hashes.uniqueFiles)}
                    <div className="small muted">Without usable MD5: {number(local?.total.hashes.postsWithoutMd5)}</div>
                  </td>
                  <td className="figure">{number(all?.posts)}</td>
                  <td className="figure">
                    {number(all?.hashCounts?.uniqueFiles)}
                    <div className="small muted">Without usable MD5: {number(all?.hashCounts?.postsWithoutMd5)}</div>
                  </td>
                  <td className="muted">{all ? formatBytes(size(all)) : "—"}</td>
                  <td className="muted">—</td>
                </tr>
                {names.map((key) => {
                  const p = published.get(key);
                  const ours = local?.sites[key];
                  const name = p?.label ?? label(key);
                  const hasPartial = !!p?.files.some((f) => installed.has(f.file));
                  return (
                    <tr key={key}>
                      <th scope="row">{name}</th>
                      <td className="figure">{number(local ? ours?.posts ?? 0 : undefined)}</td>
                      <td className="figure">
                        {number(local ? ours?.hashes.uniqueFiles ?? 0 : undefined)}
                        <div className="small muted">Without usable MD5: {number(local ? ours?.hashes.postsWithoutMd5 ?? 0 : undefined)}</div>
                      </td>
                      <td className="figure">{number(p?.posts)}</td>
                      <td className="figure">
                        {number(p?.hashCounts?.uniqueFiles)}
                        <div className="small muted">Without usable MD5: {number(p?.hashCounts?.postsWithoutMd5)}</div>
                      </td>
                      <td>
                        {!p ? <span className="muted">—</span>
                          : showing === key ? <PackProgress label={name} progress={progress ?? undefined} />
                          : manifestError ? <span className="muted">Not verified</span>
                          : have(p) ? <InSync />
                          : <button type="button" className="btn small" aria-label={`${hasPartial ? "Update" : "Add"} ${name} cache`}
                              disabled={busy || !p.files.length} onClick={() => dl.mutate(key)}>
                              {hasPartial ? "Update" : "Add"}
                            </button>}
                        {p && <div className="muted">{formatBytes(size(p))}<PendingDatabaseSpace pack={p} installed={installed} /></div>}
                      </td>
                      <td>{p && <input type="checkbox" aria-label={`Follow ${name} cache`}
                        title={`Keep the ${name} cache up to date`}
                        checked={follow.isPending && follow.variables.booru === key ? follow.variables.followed : (s?.followed?.includes(key) ?? false)}
                        disabled={follow.isPending}
                        onChange={(e) => follow.mutate({ booru: key, followed: e.target.checked })} />}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </details>
      )}
      <div className="row gap">
        <select aria-label="Shared cache export scope" value={exportSite} disabled={exporting || cleanup.isPending} onChange={(e) => setExportSite(e.target.value)}>
          <option value="">All cached sites (new manifest)</option>
          {[...(s?.localSites ?? [])].sort((a, b) => label(a).localeCompare(label(b))).map((key) => (
            <option key={key} value={key}>{published.get(key)?.label ?? label(key)} only</option>
          ))}
        </select>
        <button
          className="btn small"
          disabled={exporting || cleanup.isPending}
          title={exportSite
            ? "Reads the latest published manifest, replaces only this site, and keeps the other sites’ entries."
            : "Writes a fresh manifest from all locally cached sites. Pick the same folder later to reuse unchanged files."}
          onClick={() => exp.mutate({ booru: exportSite || null, mode: cleanupMode })}
        >
          {exporting ? "Exporting…" : exportSite ? "Export site files…" : needsMerge ? "Export without merging…" : "Export for sharing…"}
        </button>
        <button type="button" className="btn small" disabled={exporting || cleanup.isPending} onClick={() => cleanup.mutate({})}>
          {cleanup.isPending ? "Checking archives…" : "Review old archives…"}
        </button>
      </div>
      <label className="row gap wrap small">
        After export
        <select
          aria-label="Archive cleanup after export"
          disabled={exporting || cleanup.isPending}
          value={cleanupMode}
          onChange={async (e) => {
            const mode = e.target.value as ArchiveCleanupMode;
            if (mode === "auto" && !(await ask("Automatically remove obsolete Booru archives after successful exports? Only verified archives absent from both the local and live manifests will be removed. You can turn this off anytime."))) return;
            setCleanupMode(mode);
            localStorage.setItem(archiveReviewPreference, mode);
          }}
        >
          <option value="off">Keep old archives</option>
          <option value="review">Review obsolete archives</option>
          <option value="auto">Remove obsolete archives automatically</option>
        </select>
      </label>
      {cleanupMode === "auto" && <p className="small muted">Cleans only the export folder after a successful export. If the live manifest can’t be checked, nothing is removed.</p>}
      {review && (
        <div className="booru-share-summary notice small booru-archive-review" role="group" aria-label="Review obsolete Booru archives">
          <div>
            <strong>{review.files.length.toLocaleString()} obsolete archive{review.files.length === 1 ? "" : "s"} ({formatBytes(review.bytes)})</strong>
            <p>Neither the local nor the live manifest lists these files. Removing them here will show as deletions in GitHub Desktop if they are tracked.</p>
            <details><summary>Review filenames</summary><ul>{review.files.map((file) => <li key={file}>{file}</li>)}</ul></details>
          </div>
          <div className="row gap">
            <button type="button" className="btn small" disabled={cleanup.isPending || exporting} onClick={() => setReview(null)}>Keep files</button>
            <button type="button" className="btn small" disabled={cleanup.isPending || exporting} onClick={() => cleanup.mutate({ dir: review.dir, approved: review.files })}>Remove obsolete archives</button>
          </div>
        </div>
      )}
      {!!s?.localSites.length && (
        <details className="small" open={shareOpen} onToggle={(e) => setShareOpen(e.currentTarget.open)}>
          <summary>Share cache contributions</summary>
          <p className="muted">Sync and share selected sites with Argonaut-Cache, one draft at a time. The next site starts after the previous contribution is verified in the published manifest. Only changed archives are uploaded.</p>
          <div className="row gap wrap" role="group" aria-label="Sites to sync and share">
            <label>
              <input type="checkbox" checked={!!shareSites.length && shareSites.every((site) => contributionSites.includes(site))}
                disabled={sharing || configure.isPending}
                onChange={(e) => setSelectedContributions(e.target.checked ? shareSites : [])} />
              {" "}All sites
            </label>
            {shareSites.map((site) => (
              <label key={site}>
                <input type="checkbox" checked={contributionSites.includes(site)} disabled={sharing || configure.isPending}
                  onChange={(e) => setSelectedContributions(e.target.checked ? [...contributionSites, site] : contributionSites.filter((key) => key !== site))} />
                {" "}{published.get(site)?.label ?? label(site)}
              </label>
            ))}
          </div>
          <label>
            <input type="checkbox" checked={automatic} disabled={sharing || configure.isPending}
              onChange={(e) => setAutomaticContributions(e.target.checked)} />
            {" "}Automatically share selected sites after 500,000 additional exportable posts or once a week
          </label>
          <div className="row gap wrap">
            <button type="button" className="btn small" disabled={!queue.data || !submissionToken.data || busy || exporting || cleanup.isPending || sharing || configure.isPending || !contributionSites.length}
              onClick={async () => {
                const cadence = automatic ? " This also enables recurring sharing when 500,000 more posts are available or a week has passed." : "";
                if (await ask(`Sync and upload changed metadata archives for ${contributionSites.length} selected site(s) to the public The-Nautilus-Society/Argonaut-Cache repository? Each draft can automatically publish verified data after checks pass.${cadence}`)) configure.mutate();
              }}>
              {configure.isPending ? "Starting…" : "Sync and share selected"}
            </button>
            {queued && (sharing || queued.automatic) && <button type="button" className="btn small"
              disabled={pauseQueue.isPending || stopQueue.isPending}
              onClick={() => pauseQueue.mutate(!queued.paused)}>
              {queued.paused ? "Resume sharing" : "Pause sharing"}
            </button>}
            {queued?.paused && (sharing || queued.automatic) && <button type="button" className="btn small"
              disabled={stopQueue.isPending}
              onClick={async () => {
                if (await ask("Stop remaining and automatic contributions? Any existing GitHub draft is left untouched. Check its result before starting a new queue.")) stopQueue.mutate();
              }}>Stop queue</button>}
          </div>
          {!submissionToken.data && <p className="muted">Create or save a submission token under Contributor access above. Uploads require repository write permission.</p>}
          {queue.isError && <p className="small err" role="alert">{String(queue.error)}</p>}
          {queued && <div className="booru-share-summary" role="status">
            <p>{queued.paused ? "Paused · " : ""}{queued.phase || "Not started"}{queued.remaining.length > 0 && ` · ${queued.remaining.length} site(s) remaining`}</p>
            {!sharing && Object.keys(queued.awaiting ?? {}).length > 0 && <p className="muted">
              {Object.values(queued.awaiting).every((receipt) => !!receipt.url)
                ? "Uploads finished. GitHub processes the drafts independently, so you can close Argonaut now."
                : "No uploads are active. Confirmed drafts will process independently; unconfirmed uploads will be checked when Argonaut is running."}
            </p>}
            {queued.error && <p className="muted">{queued.error}</p>}
            {queued.pending && <p>{published.get(queued.pending.site)?.label ?? label(queued.pending.site)}: uploading draft.</p>}
            {Object.values(queued.awaiting ?? {}).map((receipt) => <p key={receipt.site}>{published.get(receipt.site)?.label ?? label(receipt.site)}: {receipt.url ? "Uploaded; awaiting publication" : "Upload unconfirmed; checking publication"}.{" "}
              {receipt.url && <button type="button" className="btn small" onClick={() => void openUrl(receipt.url!).catch(() => notify("Could not open the draft pull request.", "err"))}>Open draft PR</button>}
            </p>)}
            {!!queued.remaining.length && <ul>{queued.remaining.map((site, index) => <li key={site}>{published.get(site)?.label ?? label(site)}: {index === 0 ? queued.phase : "Queued"}</li>)}</ul>}
            {!!Object.keys(queued.results).length && <ul>{Object.entries(queued.results).map(([site, result]) => <li key={site}>
              <strong>{published.get(site)?.label ?? label(site)}:</strong> {result.message} · {result.posts.toLocaleString()} posts · {formatRelative(result.checkedAt)}
              {" "}{result.url && <button type="button" className="btn small" onClick={() => void openUrl(result.url!).catch(() => notify("Could not open the draft pull request.", "err"))}>Open draft PR</button>}
            </li>)}</ul>}
          </div>}
        </details>
      )}
      <StatusJobs jobs={exportJobs} />
    </div>
  );
}

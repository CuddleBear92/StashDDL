import { createPortal } from "react-dom";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { useIsMutating, useMutation, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type BooruArchiveCleanup, type BooruKey, type BooruHashCounts, type BooruCacheCounts, type BooruCacheSnapshot, type BooruPackInfo, type BooruShareProgress, type BooruShareStatus, type ContributionQueueStatus, type CreatorProfileCounts, type CreatorProfileUploadReceipt } from "../lib/api";
import { ask } from "../lib/ask";
import { formatBytes, formatRelative } from "../lib/media";
import { notify } from "./Toasts";
import { useStatusSnapshot } from "../lib/status";
import { usePersistent } from "../lib/usePersistent";
import { StatusJobs } from "./StatusPanel";
import { useTauriEvent } from "../lib/events";
import { useSites } from "../lib/site";

const exportKey = ["exportBooruCache"];
const statusKey = ["booruShare"];
const statsKey = ["booruCacheStats"];
const profileStatsKey = ["creatorProfileCacheStats"];

function number(value?: number) {
  return value == null ? "—" : value.toLocaleString();
}

const emptyCounts: BooruCacheCounts = { posts: 0, hashes: { uniqueFiles: 0, postsWithoutMd5: 0 } };

function GrowthCounts({ current, previous }: { current?: BooruCacheCounts; previous?: BooruCacheCounts | null }) {
  if (!current || !previous) return <span className="muted" title="Available after the next verified upload with live local counts.">—</span>;
  const change = (n: number) => `${n > 0 ? "+" : ""}${number(n)}`;
  return <span title="Net growth in local cached posts and distinct advertised MD5s, including imports; deletions can reduce the count.">
    {change(current.posts - previous.posts)} posts · {change(current.hashes.uniqueFiles - previous.hashes.uniqueFiles)} files
  </span>;
}

export function CacheRepositoryLink() {
  const url = "https://github.com/The-Nautilus-Society/Argonaut-Cache";
  return <a className="btn ghost small row gap-xs" href={url} target="_blank" rel="noreferrer"
    title="Open the public cache repository on GitHub" onClick={(e) => {
      e.preventDefault();
      void openUrl(url).catch(() => notify("Could not open the cache repository.", "err"));
    }}>
    {/* GitHub mark from Primer Octicons (mark-github-16, MIT). */}
    <svg width="16" height="16" viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
      <path d="M6.766 11.328c-2.063-.25-3.516-1.734-3.516-3.656 0-.781.281-1.625.75-2.188-.203-.515-.172-1.609.063-2.062.625-.078 1.468.25 1.968.703.594-.187 1.219-.281 1.985-.281.765 0 1.39.094 1.953.265.484-.437 1.344-.765 1.969-.687.218.422.25 1.515.046 2.047.5.593.766 1.39.766 2.203 0 1.922-1.453 3.375-3.547 3.64.531.344.89 1.094.89 1.954v1.625c0 .468.391.734.86.547C13.781 14.359 16 11.53 16 8.03 16 3.61 12.406 0 7.984 0 3.563 0 0 3.61 0 8.031a7.88 7.88 0 0 0 5.172 7.422c.422.156.828-.125.828-.547v-1.25c-.219.094-.5.156-.75.156-1.031 0-1.64-.562-2.078-1.609-.172-.422-.36-.672-.719-.719-.187-.015-.25-.093-.25-.187 0-.188.313-.328.625-.328.453 0 .844.281 1.25.86.313.452.64.655 1.031.655s.641-.14 1-.5c.266-.265.47-.5.657-.656"/>
    </svg>
    Argonaut-Cache ↗
  </a>;
}

function SummaryCard({ title, posts, hashes, children }: {
  title: string; posts?: number; hashes?: BooruHashCounts | null; children: ReactNode;
}) {
  return (
    <article className="booru-cache-stat">
      <h3>{title}</h3>
      <h4 className="repository-stat-heading">Booru cache</h4>
      <dl>
        <div><dt>Cached posts</dt><dd>{number(posts)}</dd></div>
        <div><dt>Unique files <small>by MD5</small></dt><dd>{number(hashes?.uniqueFiles)}</dd></div>
      </dl>
      {hashes && <p className="small muted">{number(hashes.postsWithoutMd5)} {hashes.postsWithoutMd5 === 1 ? "post" : "posts"} without a usable MD5</p>}
      {children}
    </article>
  );
}
function CreatorStatCounts({ counts }: { counts?: CreatorProfileCounts }) {
  return <div className="repository-profile-stats">
    <h4 className="repository-stat-heading">Creator profiles</h4>
    <dl>
      <div><dt>Linked account pairs</dt><dd>{number(counts?.links)}</dd></div>
      <div><dt>Booru query mappings</dt><dd>{number(counts?.booruQueries)}</dd></div>
      <div><dt>Social identifiers</dt><dd>{number(counts ? counts.socialQueries ?? 0 : undefined)}</dd></div>
      <div><dt>Blacklist entries</dt><dd>{number(counts ? counts.blacklist + counts.booruBlacklist + (counts.socialBlacklist ?? 0) : undefined)}</dd></div>
      <div><dt>Social blacklist entries</dt><dd>{number(counts ? counts.socialBlacklist ?? 0 : undefined)}</dd></div>
      <div><dt>Display names</dt><dd>{number(counts?.displayNames)}</dd></div>
    </dl>
  </div>;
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

function ContributionSitePicker({ sites, selected, onChange, label, disabled }: {
  sites: string[]; selected: string[]; onChange: (sites: string[]) => void;
  label: (site: string) => string; disabled: boolean;
}) {
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const all = sites.length > 0 && sites.every((site) => selected.includes(site));
  const count = sites.filter((site) => selected.includes(site)).length;
  const blocked = disabled || all || !sites.length;
  useEffect(() => {
    if (blocked) setOpen(false);
    if (!open || blocked) return;
    const close = (e: PointerEvent) => { if (!anchor.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener("pointerdown", close);
    return () => document.removeEventListener("pointerdown", close);
  }, [open, blocked]);
  return <>
    <label className="check">
      <input type="checkbox" checked={all} disabled={disabled || !sites.length}
        onChange={(e) => onChange(e.target.checked ? sites : [])} />
      All sites
    </label>
    <div className="popover-anchor cache-site-picker" ref={anchor} onKeyDown={(e) => {
      if (e.key === "Escape" && open) { e.stopPropagation(); setOpen(false); trigger.current?.focus(); }
    }}>
      <button ref={trigger} type="button" className="btn small" disabled={blocked}
        aria-expanded={open && !blocked} aria-controls={id} onClick={() => setOpen(!open)}>
        {all ? `All ${sites.length} sites` : count ? `${count} site${count === 1 ? "" : "s"} selected` : "Select sites"} ▾
      </button>
      {open && !blocked && <div className="popover cache-site-options" id={id} role="group" aria-label="Sites to sync and share">
        {sites.map((site) => <label key={site} className="check">
          <input type="checkbox" checked={selected.includes(site)}
            onChange={(e) => onChange(e.target.checked ? [...selected, site] : selected.filter((key) => key !== site))} />
          {label(site)}
        </label>)}
      </div>}
    </div>
  </>;
}

function queueCounts(queue: ContributionQueueStatus) {
  const waiting = Object.values(queue.awaiting ?? {});
  const done = Object.entries(queue.results).filter(([site]) => (queue.batchSites ?? queue.sites).includes(site) && !queue.awaiting?.[site] && !queue.remaining.includes(site));
  const failed = done.filter(([, result]) => result.failed).length;
  return [
    `${done.length - failed} complete`, `${waiting.filter((receipt) => receipt.url).length} awaiting publication`,
    waiting.some((receipt) => !receipt.url) && `${waiting.filter((receipt) => !receipt.url).length} unconfirmed`,
    `${queue.remaining.length} remaining`, failed > 0 && `${failed} need${failed === 1 ? "s" : ""} attention`,
  ].filter(Boolean).join(" · ");
}

function ContributionRows({ queue, local, label, onRetry, retryDisabled, retryPending }: {
  queue: ContributionQueueStatus; local?: BooruCacheSnapshot | null; label: (site: string) => string;
  onRetry: (site: string) => void; retryDisabled: boolean; retryPending: string[];
}) {
  const waiting = queue.awaiting ?? {};
  const current = queue.pending?.site ?? queue.remaining[0];
  const sites = [...new Set([...(current ? [current] : []), ...Object.keys(waiting), ...queue.remaining, ...Object.keys(queue.results)])];
  return <div className="booru-cache-table-scroll">
    <table className="table small cache-contribution-table">
      <thead><tr><th scope="col">Site</th><th scope="col">Status</th><th scope="col">Posts / checked</th><th scope="col">Since last upload</th><th scope="col">PR</th></tr></thead>
      <tbody>{sites.map((site) => {
        const receipt = waiting[site];
        const result = queue.results[site];
        const active = queue.remaining.includes(site) || queue.pending?.site === site;
        const status = receipt ? (receipt.url ? "Awaiting publication" : "Upload unconfirmed")
          : active ? (site === current ? queue.paused ? "Paused" : queue.phase : "Queued")
          : result?.message ?? "Queued";
        const url = receipt?.url ?? (!active && !receipt ? result?.url : undefined);
        return <tr key={site}>
          <th scope="row">{label(site)}</th>
          <td className={receipt ? receipt.url ? "muted" : "warn-text" : active ? "muted" : result?.failed ? "err-text" : "ok-text"}>{status}</td>
          <td className="muted">{!receipt && !active && result ? <>{number(result.posts)} · {formatRelative(result.checkedAt)}</> : "—"}</td>
          <td className="small"><GrowthCounts current={local?.live ? local.sites[site] ?? emptyCounts : undefined}
            previous={queue.growthBaselines?.[site]?.site} /></td>
          <td>
            {url && <button type="button" className="btn ghost small" onClick={() => void openUrl(url).catch(() => notify("Could not open the contribution pull request.", "err"))}>Open ↗</button>}
            {!receipt && !active && result?.failed && <button type="button" className="btn small" disabled={retryDisabled || retryPending.includes(site)}
              aria-label={`Retry ${label(site)} contribution`} onClick={() => onRetry(site)}>{retryPending.includes(site) ? "Queuing…" : "Retry"}</button>}
          </td>
        </tr>;
      })}</tbody>
    </table>
  </div>;
}

/**
 * Settings → Shared Cache: the shared booru cache. Someone who filled their cache
 * exports it (one set of files for both per-booru and all-booru downloads) to
 * the repository's booru-cache folder; everyone else downloads the packs
 * here instead of paging through the boorus themselves.
 */
export function BooruShare({ label, contributorAccess, backgroundFill, creatorProfiles }: {
  label: (site: BooruKey) => string; contributorAccess: ReactNode; backgroundFill: ReactNode;
  creatorProfiles: (locked: boolean, onBusy: (busy: boolean) => void) => ReactNode;
}) {
  const qc = useQueryClient();
  const [combinedBusy, setCombinedBusy] = useState("");
  const [profileBusy, setProfileBusy] = useState(false);
  const [combinedReceipt, setCombinedReceipt] = useState<CreatorProfileUploadReceipt | null>(null);
  const profileStats = useQuery({ queryKey: profileStatsKey, queryFn: api.creatorProfileCacheStats, staleTime: 30_000, refetchInterval: 60_000 });
  const mirrorSites = useSites();
  useTauriEvent("creator-links-changed", () => void qc.invalidateQueries({ queryKey: profileStatsKey }));
  useTauriEvent("creator-profile-stats-changed", () => void qc.invalidateQueries({ queryKey: profileStatsKey }));
  const syncProfiles = useMutation({
    mutationFn: api.syncSharedCreatorLinks,
    onSuccess: async (r) => {
      await Promise.all([qc.invalidateQueries({ queryKey: profileStatsKey }), qc.invalidateQueries({ queryKey: ["creatorProfiles"] })]);
      notify(r.unchanged ? "Creator profiles are up to date" : `Imported ${r.added.toLocaleString()} links · ${(r.queriesAdded ?? 0).toLocaleString()} queries · ${(r.socialAdded ?? 0).toLocaleString()} social identifiers`);
    },
    onError: (e) => notify(String(e), "err"),
  });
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
  const batchSites = queued?.batchSites ?? queued?.sites ?? [];
  const processed = batchSites.filter((site) => !queued?.remaining.includes(site) && (queued?.awaiting?.[site] || queued?.results[site])).length;
  const automatic = automaticContributions ?? queued?.automatic ?? false;
  const sharing = !!queued && (!!queued.remaining.length || !!queued.pending);
  const [shareOpen, setShareOpen] = usePersistent("booru-share-contributions-open", false);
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
  const [retryPending, setRetryPending] = useState<string[]>([]);
  const [retryAllPending, setRetryAllPending] = useState(false);
  const failedSites = queued ? Object.keys(queued.results).filter((site) => queued.results[site].failed
    && !queued.awaiting?.[site] && !queued.remaining.includes(site) && queued.pending?.site !== site) : [];
  const requestRetry = async (site: string | null) => {
    if (site === null) setRetryAllPending(true);
    else setRetryPending((current) => [...current, site]);
    try {
      const count = await api.retryContributionSite(site);
      await queue.refetch();
      notify(count === 0 ? "No additional sites need retry." : `${count} site${count === 1 ? "" : "s"} queued for retry.`);
    } catch (e) {
      notify(String(e), "err");
    } finally {
      if (site === null) setRetryAllPending(false);
      else setRetryPending((current) => current.filter((key) => key !== site));
    }
  };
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
  const [cacheMenu, setCacheMenu] = useState<{ key: string; name: string; x: number; y: number } | null>(null);
  const [clearTarget, setClearTarget] = useState<{ key: string; name: string } | null>(null);
  const clearDialog = useRef<HTMLDialogElement>(null);
  const menuBox = useRef<HTMLDivElement>(null);
  const confirmTitle = useId();
  useEffect(() => {
    if (!cacheMenu) return;
    const close = (e: Event) => { if (!menuBox.current?.contains(e.target as Node)) setCacheMenu(null); };
    const escape = (e: KeyboardEvent) => { if (e.key === "Escape") setCacheMenu(null); };
    window.addEventListener("pointerdown", close);
    window.addEventListener("contextmenu", close, true);
    window.addEventListener("keydown", escape);
    window.addEventListener("resize", close);
    return () => {
      window.removeEventListener("pointerdown", close);
      window.removeEventListener("contextmenu", close, true);
      window.removeEventListener("keydown", escape);
      window.removeEventListener("resize", close);
    };
  }, [cacheMenu]);
  useEffect(() => {
    if (clearTarget && !clearDialog.current?.open) clearDialog.current?.showModal();
  }, [clearTarget]);
  const clearSite = useMutation({
    mutationFn: api.clearLocalBooruCache,
    onSuccess: async (n) => {
      clearDialog.current?.close();
      setClearTarget(null);
      setSelectedContributions(null);
      notify(`Removed ${n.toLocaleString()} local cached posts. Downloaded files were not touched.`);
      await Promise.all([refresh(qc), qc.invalidateQueries({ queryKey: statsKey }), queue.refetch(),
        qc.invalidateQueries({ queryKey: ["booruCachedGapRanges"] }), qc.invalidateQueries({ queryKey: ["booruScanStatus"] }), qc.invalidateQueries({ queryKey: ["booruScanPosts"] })]);
    },
    onError: (e) => notify(String(e), "err"),
  });
  const busy = progress != null || dl.isPending || offline.isPending || clearSite.isPending || !!combinedBusy;
  const showing = progress && (progress.phase === "downloading" || progress.phase === "importing") ? progress.booru : dl.isPending ? dl.variables : undefined;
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
  const lastUpload = Object.values(queued?.growthBaselines ?? {}).sort((a, b) => b.at - a.at)[0];
  const names = [...new Set([...published.keys(), ...(s?.localSites ?? []), ...Object.keys(local?.sites ?? {})])]
    .sort((a, b) => (published.get(a)?.label ?? label(a)).localeCompare(published.get(b)?.label ?? label(b)));
  const lastExportSite = s?.lastExportBooru ? m?.packs.find((p) => p.booru === s.lastExportBooru) : all;
  const needsMerge = !!s?.lastExport && !manifestError && !!lastExportSite?.files.some((f) => !installed.has(f.file));
  const estimatedDbBytes = all ? estimatePendingDatabaseBytes(all, installed) : 0;
  const profiles = profileStats.data;
  const registry = profiles?.published?.sites ?? [];
  const missingSiteIds = (profiles?.published?.version ?? 0) >= 2 ? [...new Set([
    ...(profiles?.missingSiteIds ?? []),
    ...(mirrorSites.data?.flatMap(site => site.services.map(service => `service:${service}`)) ?? []).filter(site => !registry.includes(site)),
  ])].sort() : [];
  const canShareAll = !!submissionToken.data && !!queue.data && !sharing && !busy
    && !configure.isPending && !profileBusy && !syncProfiles.isPending && !exporting && !cleanup.isPending && !recount.isPending;
  async function shareAll() {
    if (!canShareAll) return;
    const sites = [...shareSites];
    setCombinedReceipt(null);
    setCombinedBusy("Syncing creator profiles…");
    let profileSubmitted = false;
    try {
      const preview = await api.previewCreatorProfileUpload();
      const current = await api.creatorProfileCacheStats();
      qc.setQueryData(profileStatsKey, current);
      const noChanges = current.matchesPublished;
      const summary = `${number(preview.links)} linked account pairs · ${number(preview.booruQueries)} Booru query mappings · ${number(preview.socialQueries ?? 0)} social identifiers · ${number(preview.blacklist + preview.booruBlacklist + (preview.socialBlacklist ?? 0))} blacklist entries · ${number(preview.displayNames)} display names`;
      const excluded = preview.excludedEntries ? ` ${number(preview.excludedEntries)} entries with missing site IDs stay local and will not be uploaded.` : "";
      setCombinedBusy("Review contribution…");
      if (!await ask(`Sync and share both public caches? Creator profiles first: ${noChanges ? "already matches the published snapshot; no new draft needed" : `${summary} (${formatBytes(preview.bytes)}, snapshot ${preview.sha256.slice(0, 12)}…)`}.${excluded} Then queue all ${sites.length} eligible Booru sites once. Your recurring site selection is unchanged.`)) return;
      const freshQueue = await api.contributionQueueStatus();
      if (freshQueue.pending || freshQueue.remaining.length) throw new Error("A Booru contribution queue started in the meantime. Finish or stop it before sharing all.");
      if (!noChanges) {
        setCombinedBusy("Submitting creator profiles first…");
        const receipt = await api.submitCreatorProfileUpload(preview.sha256);
        setCombinedReceipt(receipt);
        profileSubmitted = true;
      }
      if (sites.length) {
        setCombinedBusy("Queuing every Booru site…");
        await api.configureContributionQueue(sites, false, true);
        await queue.refetch();
        notify(noChanges ? "Creator profiles already match; Booru sharing queued." : "Creator profile draft submitted first; Booru sharing queued.");
      } else notify(noChanges ? "Creator profiles already match; no eligible Booru sites." : "Creator profile draft submitted; no eligible Booru sites.");
    } catch (e) {
      notify(`${profileSubmitted ? "Creator proposal submitted; Booru sharing not started. " : ""}${String(e)}`, "err");
    } finally {
      setCombinedBusy("");
      void qc.invalidateQueries({ queryKey: profileStatsKey });
      void queue.refetch();
    }
  }

  return (
    <>
      {cacheMenu && createPortal(<div ref={menuBox} className="context-menu" style={{left: cacheMenu.x, top: cacheMenu.y}}
        onContextMenu={(e) => e.preventDefault()}>
        <button type="button" className="danger" disabled={busy || sharing || exporting || recount.isPending}
          onClick={() => { clearSite.reset(); setClearTarget(cacheMenu); setCacheMenu(null); }}>Clear local cache…</button>
      </div>, document.body)}
      <dialog ref={clearDialog} className="optimization-confirm" aria-labelledby={confirmTitle}
        onCancel={(e) => { if (clearSite.isPending) e.preventDefault(); }}
        onClose={() => setClearTarget(null)}>
        {clearTarget && <>
          <span className="optimization-confirm-kicker">Local cache maintenance</span>
          <h2 id={confirmTitle}>Clear {clearTarget.name} cache?</h2>
          <p>Remove this site's cached posts, tags, lookup results and scan history from this device. Other sites' cached posts and shared MD5s, downloaded files, and the published cache are not deleted.</p>
          <ul><li>Stop following this site's published cache and remove it from automatic contributions.</li>
            <li>Background Cache Fill must be off for this site. Browsing it or looking up files on it again can rebuild its local cache.</li></ul>
          <p className="muted small">This cannot be undone locally. Database space becomes reusable; the database file may not immediately shrink.</p>
          {clearSite.isError && <p className="err" role="alert">{String(clearSite.error)}</p>}
          <footer className="row gap" style={{justifyContent:"flex-end"}}>
            <button type="button" className="btn" autoFocus disabled={clearSite.isPending} onClick={() => clearDialog.current?.close()}>Cancel</button>
            <button type="button" className="btn danger" disabled={clearSite.isPending} onClick={() => clearSite.mutate(clearTarget.key)}>{clearSite.isPending ? "Clearing…" : "Clear local cache"}</button>
          </footer>
        </>}
      </dialog>
      <section className="card booru-share">
        <div className="row between gap wrap"><h2>Shared repository overview</h2><CacheRepositoryLink /></div>
        <p className="small muted">Your local metadata and the last checked public repository. Uploaded data is verified and published independently.</p>
        <div className="booru-cache-stat-grid">
          <SummaryCard title="Your cache" posts={local?.total.posts} hashes={local?.total.hashes}>
            <p className="small" title="Overall net growth since the most recent verified upload of any site. Files are deduplicated across all sites.">
              <span className="muted">Since last upload: </span><GrowthCounts current={local?.live ? local.total : undefined} previous={lastUpload?.total} />
              {lastUpload && <span className="muted"> · {formatRelative(lastUpload.at)}</span>}
            </p>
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
            <CreatorStatCounts counts={profiles?.local} />
            <p className="small muted">{profiles ? `${formatBytes(profiles.localBytes)} local compact JSON` : profileStats.isPending ? "Counting profiles…" : "Creator counts unavailable"}</p>
          </SummaryCard>
          <SummaryCard title="Published repository" posts={all?.posts} hashes={all?.hashCounts}>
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
            <CreatorStatCounts counts={profiles?.published?.counts} />
            <p className="small muted" title={profiles?.published ? new Date(profiles.published.checkedAt * 1000).toLocaleString() : undefined}>
              {profiles?.published ? `Last successful sync ${formatRelative(profiles.published.checkedAt)} · ${formatBytes(profiles.published.bytes)} JSON · v${profiles.published.version}` : "Published creator counts not checked yet"}
            </p>
            <div className="row gap wrap small">
              <button type="button" className="btn small" disabled={busy || profileBusy || syncProfiles.isPending} onClick={() => syncProfiles.mutate()}>{syncProfiles.isPending ? "Syncing…" : "Sync profiles now"}</button>
              {profiles?.published && <span className={profiles.matchesPublished ? "ok-text" : "muted"}>{profiles.matchesPublished ? "✓ Matches published snapshot" : "Local mappings differ"}</span>}
            </div>
            {(profileStats.isError || syncProfiles.isError) && <p className="small err" role="alert">{String(profileStats.error ?? syncProfiles.error)}</p>}
          </SummaryCard>
        </div>
        {(profiles?.published?.version ?? 0) >= 2 && <details className="repository-registry">
          <summary>Numeric site registry · {registry.length.toLocaleString()} IDs {missingSiteIds.length ? `· ${missingSiteIds.length} missing` : "· All supported IDs registered"}</summary>
          {missingSiteIds.length ? <><p className="small warn-text">These sites have no published ID. Any affected creator mappings remain local until the registry is updated.</p><div className="row gap-xs wrap">{missingSiteIds.map(site => <code key={site}>{site}</code>)}</div></> : <p className="small muted">No supported site or local mapping is missing an ID in the last checked registry.</p>}
          <button className="btn ghost small" type="button" onClick={() => void openUrl("https://github.com/The-Nautilus-Society/Argonaut-Cache/blob/main/creator-links/site_ids.json").catch(e => notify(String(e),"err"))}>Open site_ids.json ↗</button>
        </details>}
        <div className="row gap wrap">
          <button type="button" className="btn primary" disabled={!canShareAll} onClick={() => void shareAll()}>{combinedBusy || "Sync & share all"}</button>
          <span className="small muted">Creator profiles first, then every eligible Booru site once. Leaves automatic sharing settings unchanged.</span>
        </div>
        {combinedReceipt && <p className="small" role="status">Creator profile proposal: {combinedReceipt.detail} <a href={combinedReceipt.prUrl} onClick={e => {e.preventDefault();void openUrl(combinedReceipt.prUrl).catch(e => notify(String(e),"err"));}}>Open PR ↗</a></p>}
        {contributorAccess}
      </section>
      {creatorProfiles(!!combinedBusy || syncProfiles.isPending, setProfileBusy)}
      <section className="card cache-sharing-card">
        <div className="row between gap wrap">
          <h2>Share cache contributions</h2>
        </div>
        <p className="small muted">Only changed archives are uploaded. All selected sites are submitted in turn while GitHub verifies and publishes each draft independently.</p>
        {!submissionToken.data && <p className="small muted" role="status">Contributor access is required to upload. Downloads, local exports and background cache fill remain available.</p>}
        <fieldset className="cache-share-controls" disabled={!submissionToken.data || sharing || configure.isPending || !!combinedBusy || profileBusy}>
          <div className="row gap wrap">
            <ContributionSitePicker
              sites={shareSites} selected={contributionSites} onChange={setSelectedContributions}
              label={(site) => published.get(site)?.label ?? label(site)} disabled={!submissionToken.data || sharing || configure.isPending || !!combinedBusy || profileBusy}
            />
            <button type="button" className="btn small primary"
              disabled={!queue.data || busy || exporting || cleanup.isPending || !shareSites.length || !contributionSites.length}
              onClick={async () => {
                const cadence = automatic ? " This also enables recurring sharing when 500,000 more posts are available or a week has passed." : "";
                if (await ask(`Sync and upload changed metadata archives for ${contributionSites.length} selected site(s) to the public The-Nautilus-Society/Argonaut-Cache repository? Each draft can automatically publish verified data after checks pass.${cadence}`)) configure.mutate();
              }}>
              {configure.isPending ? "Starting…" : "Sync and share selected"}
            </button>
          </div>
          <label className="check small">
            <input type="checkbox" checked={automatic} onChange={(e) => setAutomaticContributions(e.target.checked)} />
            Automatically share selected sites after 500,000 additional exportable posts or once a week
          </label>
        </fieldset>
        {queued && (sharing || queued.automatic || failedSites.length > 0) && <div className="row gap wrap">
          {failedSites.length > 0 && <button type="button" className="btn small" disabled={!submissionToken.data || retryAllPending}
            onClick={async () => {
              if (await ask(`Queue all ${failedSites.length} failed sites for retry? Ongoing uploads and awaiting PRs will keep their places.`)) void requestRetry(null);
            }}>{retryAllPending ? "Queuing…" : `Retry all failed (${failedSites.length})`}</button>}
          {(sharing || queued.automatic) && <button type="button" className="btn small" disabled={pauseQueue.isPending || stopQueue.isPending}
            onClick={() => pauseQueue.mutate(!queued.paused)}>
            {queued.paused ? "Resume sharing" : "Pause sharing"}
          </button>}
          {queued.paused && <button type="button" className="btn small" disabled={stopQueue.isPending}
            onClick={async () => {
              if (await ask("Stop remaining and automatic contributions? Any existing GitHub draft is left untouched. Check its result before starting a new queue.")) stopQueue.mutate();
            }}>Stop queue</button>}
        </div>}
        {queue.isError && <p className="small err" role="alert">{String(queue.error)}</p>}
        {queued && (
          <>
            <div className="booru-cache-stat cache-contribution-progress" role="status">
              <div>
                <h3>{queued.paused ? "Paused · " : ""}{queued.phase || "Not started"}</h3>
                <p className="small muted">{queueCounts(queued)}</p>
                {!sharing && Object.keys(queued.awaiting ?? {}).length > 0 && <p className="small muted">
                  {Object.values(queued.awaiting).every((receipt) => !!receipt.url)
                    ? "Uploads finished. You can close Argonaut; GitHub will continue processing."
                    : "No uploads are active. Unconfirmed uploads will be checked when Argonaut is running."}
                </p>}
                {queued.error && <p className="small err">{queued.error}</p>}
              </div>
              <div className="cache-progress-meter">
                {sharing && exportJobs.length > 0 ? <StatusJobs jobs={exportJobs} /> : batchSites.length > 0 && <>
                  <div className="small muted">{processed}/{batchSites.length} sites processed locally</div>
                  <progress aria-label="Contribution sites processed" max={batchSites.length}
                    value={processed} />
                </>}
              </div>
            </div>
            {(batchSites.length > 0 || Object.keys(queued.results).length > 0) &&
              <details className="cache-contribution-details" open={shareOpen} onToggle={(e) => setShareOpen(e.currentTarget.open)}>
                <summary>Site-by-site contribution status</summary>
                <p className="small muted">Growth is measured from the start of each site’s last verified upload. Unknown until a new upload is verified.</p>
                <ContributionRows queue={queued} local={local} label={(site) => published.get(site)?.label ?? label(site)}
                  retryDisabled={!submissionToken.data} retryPending={retryPending}
                  onRetry={async (site) => {
                    if (await ask(`Queue ${published.get(site)?.label ?? label(site)} for retry? The current selection and other submissions stay unchanged.`)) void requestRetry(site);
                  }} />
              </details>}
          </>
        )}
      </section>
      <section className="card booru-share">
        <h2>Published cache downloads</h2>
        {estimatedDbBytes > 0 && (
          <p className="small warn-text">
            <strong>Disk space:</strong> Allow roughly {formatBytes(estimatedDbBytes)} of added database space if all remaining posts
            are new to you, plus temporary import space. Actual growth depends on tags and how much you already have.
          </p>
        )}
        {(local || all || names.length > 0) && (
          <details open={perBooruOpen} onToggle={(e) => setPerBooruOpen(e.currentTarget.open)}>
            <summary>Per-site breakdown</summary>
            <p className="small muted">Unique counts use advertised MD5s, not downloaded bytes. A local file shared across sites is counted once in your overall total. Right-click a site to clear its local cache.</p>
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
                      <tr key={key} onContextMenu={(e) => {
                        if (!(ours?.posts || (s?.localSites ?? []).includes(key))) return;
                        e.preventDefault();
                        setCacheMenu({ key, name, x: Math.max(0, Math.min(e.clientX, window.innerWidth - 245)), y: Math.max(0, Math.min(e.clientY, window.innerHeight - 55)) });
                      }}>
                        <th scope="row">{name}{(ours?.posts || (s?.localSites ?? []).includes(key)) ? <button type="button" className="btn ghost small" aria-label={`Actions for ${name}`} onClick={(e) => {
                          const rect = e.currentTarget.getBoundingClientRect();
                          setCacheMenu({ key, name, x: Math.max(0, Math.min(rect.left, window.innerWidth - 245)), y: Math.max(0, Math.min(rect.bottom, window.innerHeight - 55)) });
                        }}>⋯</button> : null}</th>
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
      </section>
      {backgroundFill}
      <section className="card booru-share">
        <details className="cache-local-tools">
          <summary>Local cache import and export</summary>
          <p className="small muted">Manual archive files for offline import, backup or sharing outside the contributor queue.</p>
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
            </>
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
          {exporting && <StatusJobs jobs={exportJobs.filter((job) => job.kind === "booru-export")} />}
        </details>
      </section>
    </>
  );
}

import { useDebounced } from "../lib/useDebounced";
import { useEffect, useState } from "react";
import { RevealHeader } from "../components/RevealHeader";
import { useUrlState } from "../lib/urlState";
import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type BooruCard, type LibraryPost, type LibraryQuery, type SiteId } from "../lib/api";
import { kindFromName, localSrc } from "../lib/media";
import { MediaViewer, type ViewerItem } from "../components/MediaViewer";
import { CreatorPicker, type Pick } from "../components/CreatorPicker";
import { useTauriEvent } from "../lib/events";
import { formatBytes, formatRelative } from "../lib/media";
import { useSites } from "../lib/site";
import { CreatorCard } from "../components/CreatorCard";
import { refreshLibrary } from "../components/CreatorMenu";
import { BooruLibraryCard, useBoorus } from "../components/Boorus";
import { BooruSelect } from "../components/BooruSelect";
import { PostCard } from "../components/PostCard";
import { InfiniteSentinel } from "../components/InfiniteSentinel";
import { DownloadedFiles } from "../components/SavedFileGallery";

type Tab = "creators" | "posts" | "boorus" | "files";

// An IPC call already running can't be aborted. Let it finish, but don't
// send superseded searches to SQLite or run several scans at once.
let libraryRead: Promise<unknown> = Promise.resolve();
function loadLibraryPosts(query: LibraryQuery, offset: number, signal: AbortSignal) {
  const next = libraryRead.then(() => {
    signal.throwIfAborted();
    return api.libraryPosts(query, offset);
  });
  libraryRead = next.catch(() => undefined);
  return next;
}

/** Everything downloaded, followed or not. */
export function LibraryPage() {
  const qc = useQueryClient();
  const sites = useSites();
  const [lastTab] = useState<Tab>(() => (localStorageGet("libraryTab") as Tab) || "creators");
  const [tabParam, setTabParam] = useUrlState("tab");
  const tab: Tab = tabParam === "files" || tabParam === "creators" || tabParam === "posts" || tabParam === "boorus" ? tabParam : lastTab;
  const [fileSite, setFileSite] = useUrlState("fileSite", "all");
  // Search and filters live in the URL, so coming back here restores them.
  const [siteParam, setSiteParam] = useUrlState("site", "all");
  // The Boorus tab picks among the boorus ("booru:<key>"); the others among sites.
  const site = (siteParam.startsWith("booru:") ? "all" : siteParam) as SiteId | "all";
  const [booruSite, setBooruSite] = useUrlState("booru", "all");
  const setSite = (s: SiteId | "all") => setSiteParam(s);
  const [urlQ, setUrlQ] = useUrlState("q");
  const [q, setQ] = useState(urlQ);
  const [sort, setSort] = useUrlState("sort", "recent");
  const dq = useDebounced(q);
  useEffect(() => setUrlQ(dq), [dq, setUrlQ]);

  useEffect(() => localStorageSet("libraryTab", tab), [tab]);
  const refresh = () => {
    qc.invalidateQueries({ queryKey: ["libraryCreators"] });
    qc.invalidateQueries({ queryKey: ["libraryPosts"] });
  };
  useTauriEvent("download-status", refresh);

  // A booru (posts only): "booru:<key>".
  const boorus = useBoorus();
  const libBoorus = useQuery({ queryKey: ["libraryBoorus"], queryFn: api.libraryBoorus, staleTime: 60_000 });
  const creatorSite = site;
  const creators = useQuery({
    queryKey: ["libraryCreators", creatorSite, dq, sort],
    queryFn: () => api.libraryCreators(creatorSite, dq, sort),
    enabled: tab === "creators",
  });
  // Posts tab filters, all in the URL.
  const [inc, setInc] = useUrlState("inc");
  const [exc, setExc] = useUrlState("exc");
  const [kindsParam, setKinds] = useUrlState("kinds");
  const [booruKindParam, setBooruKind] = useUrlState("booruKind");
  const booruKind = booruKindParam === "image" || booruKindParam === "gif" || booruKindParam === "video" ? booruKindParam : "";
  const [stateParam, setStateParam] = useUrlState("state");
  const [hydrusParam, setHydrusParam] = useUrlState("hydrus");
  const settings = useQuery({ queryKey: ["settings"], queryFn: api.settings });
  const hasHydrus = (settings.data?.hydrus.clients.length ?? 0) > 0;
  const [minF, setMinF] = useUrlState("minf");
  const [maxF, setMaxF] = useUrlState("maxf");
  const [psort, setPsort] = useUrlState("psort", "downloaded");
  const [ascParam, setAsc] = useUrlState("asc");
  const split = (v: string) => (v ? v.split(",") : []);
  const picks: Record<string, Pick> = Object.fromEntries([
    ...split(inc).map((k) => [k, "in" as Pick]),
    ...split(exc).map((k) => [k, "out" as Pick]),
  ]);
  const setPicks = (p: Record<string, Pick>) => {
    const e = Object.entries(p);
    setInc(e.filter(([, v]) => v === "in").map(([k]) => k).join(","));
    setExc(e.filter(([, v]) => v === "out").map(([k]) => k).join(","));
  };
  const kinds = split(kindsParam) as LibraryQuery["kinds"];
  const toggleKind = (k: LibraryQuery["kinds"][number]) =>
    setKinds((kinds.includes(k) ? kinds.filter((x) => x !== k) : [...kinds, k]).join(","));
  const num = (v: string) => (v.trim() && !Number.isNaN(Number(v)) ? Math.max(0, Math.floor(Number(v))) : null);
  const query: LibraryQuery = {
    // "booru:<key>" is taken as a site by the backend.
    site: tab === "boorus" ? (booruSite === "all" ? null : (booruSite as SiteId)) : site === "all" ? null : site,
    boorus: tab === "boorus" ? "only" : "no",
    q: dq,
    include: split(inc),
    exclude: split(exc),
    kinds: tab === "boorus"
      ? (booruKind ? [booruKind] : [])
      : kinds,
    state: (stateParam as LibraryQuery["state"]) || "",
    hydrus: hasHydrus ? (hydrusParam as LibraryQuery["hydrus"]) || "" : "",
    minFiles: num(minF),
    maxFiles: num(maxF),
    sort: psort as LibraryQuery["sort"],
    asc: ascParam === "1",
  };
  const pickable = useQuery({
    queryKey: ["libraryCreators", site, "", "name"],
    queryFn: () => api.libraryCreators(creatorSite, "", "name"),
    enabled: tab === "posts" || tab === "boorus",
  });
  const posts = useInfiniteQuery({
    queryKey: ["libraryPosts", query],
    queryFn: ({ pageParam, signal }) => loadLibraryPosts(query, pageParam, signal),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
    enabled: tab === "posts" || tab === "boorus",
  });
  const postItems = posts.data?.pages.flatMap((p) => p.items) ?? [];
  // Boorus tab: one file per card; the viewer goes through all of them.
  const booruItems = postItems.filter((lp): lp is LibraryPost & { booru: BooruCard } => !!lp.booru?.libraryId);
  const viewerItems: ViewerItem[] = booruItems.map((lp) => {
    const b = lp.booru;
    return {
      src: localSrc(b.libraryId!),
      localId: b.libraryId!,
      name: b.name ?? `${boorus.label(b.booru)} ${b.postId}`,
      link: { label: `${boorus.label(b.booru)} #${b.postId}`, url: b.url },
      kind: b.name ? kindFromName(b.name) : "image",
      hashes: { libraryId: b.libraryId },
      booru: { label: boorus.label(b.booru), postId: b.postId, url: b.url, fileUrl: null, md5: null, width: null, height: null, sources: [] },
    };
  });
  const [viewing, setViewing] = useState<number | null>(null);
  const galleryKey = JSON.stringify(query);
  useEffect(() => setViewing(null), [galleryKey]);
  const viewAt = (i: number) => {
    setViewing(i);
    // Near the end: the next page, so the viewer can go on.
    if (i >= viewerItems.length - 3 && posts.hasNextPage && !posts.isFetchingNextPage) void posts.fetchNextPage({ cancelRefetch: false });
  };
  const list = creators.data ?? [];
  const totals = list.reduce((a, c) => ({ bytes: a.bytes + c.bytes, files: a.files + c.files, posts: a.posts + c.posts }), {
    bytes: 0,
    files: 0,
    posts: 0,
  });

  const tabs = (
    <div className="tabs">
      <button className={tab === "creators" ? "active" : ""} onClick={() => setTabParam("creators")}>
        Creators
      </button>
      <button className={tab === "posts" ? "active" : ""} onClick={() => setTabParam("posts")}>
        Posts
      </button>
      <button className={tab === "files" ? "active" : ""} onClick={() => setTabParam("files")}>
        Files
      </button>
      {!!libBoorus.data?.length && (
        <button className={tab === "boorus" ? "active" : ""} onClick={() => setTabParam("boorus")}>
          Boorus
        </button>
      )}
    </div>
  );
  if (tab === "files") return (
    <div className="page">
      <header className="page-head"><h1>Downloaded</h1>{tabs}</header>
      <DownloadedFiles site={fileSite} setSite={setFileSite} />
    </div>
  );

  return (
    <div className="page">
      <RevealHeader>
      <header className="page-head">
        <h1>Downloaded</h1>
        {tabs}
        <div className="toolbar">
          <input
            className="search"
            list={tab === "boorus" ? "downloaded-booru-local-tags" : undefined}
            placeholder={
              tab === "creators"
                ? "Search downloaded creators…"
                : tab === "boorus"
                  ? "Search booru files by tags or creator…"
                  : "Search titles, text, tags, creators…"
            }
            value={q}
            onChange={(e) => setQ(e.target.value)}
          />
          {tab === "boorus" && (
            <datalist id="downloaded-booru-local-tags">
              <option value="booru_md5_mismatch" label="Files with a Booru MD5 mismatch" />
            </datalist>
          )}
          {tab === "boorus" ? (
            <BooruSelect
              value={booruSite.startsWith("booru:") ? booruSite.slice(6) : ""}
              onChange={(key) => setBooruSite(key ? `booru:${key}` : "all")}
              sites={boorus.byOrder(libBoorus.data ?? [], (k) => k).map((key) => ({ key, label: boorus.label(key) }))}
              allLabel="All boorus"
              groupBoards={false}
            />
          ) : (
            <select value={site} onChange={(e) => setSite(e.target.value as SiteId | "all")}>
              <option value="all">All sites</option>
              {sites.data?.map((s) => (
                <option key={s.id} value={s.id}>
                  {s.label}
                </option>
              ))}
            </select>
          )}
          {tab === "boorus" && (
            <select aria-label="File type" value={booruKind} onChange={(e) => setBooruKind(e.target.value)}>
              <option value="">All files</option>
              <option value="image">Images</option>
              <option value="gif">GIFs</option>
              <option value="video">Videos</option>
            </select>
          )}
          {tab !== "creators" && (
            <>
              <CreatorPicker creators={pickable.data ?? []} picks={picks} onChange={setPicks} />
              <select value={psort} onChange={(e) => setPsort(e.target.value)} title="Order">
                <option value="downloaded">Download date</option>
                <option value="published">Post date</option>
                <option value="size">Size on disk</option>
                <option value="files">Number of files</option>
                <option value="duration">Video length</option>
              </select>
              <button
                className="btn"
                title={query.asc ? "Oldest / smallest first" : "Newest / largest first"}
                onClick={() => setAsc(query.asc ? "" : "1")}
              >
                {query.asc ? "↑" : "↓"}
              </button>
            </>
          )}
          {tab === "creators" && (
            <select value={sort} onChange={(e) => setSort(e.target.value)}>
              <option value="recent">Recently downloaded</option>
              <option value="size">Largest</option>
              <option value="files">Most files</option>
              <option value="name">Name</option>
            </select>
          )}
        </div>
        {tab === "creators" && creators.data && (
          <div className="muted small">
            {list.length} creators · {totals.posts.toLocaleString()} posts · {totals.files.toLocaleString()} files ·{" "}
            {formatBytes(totals.bytes)} on disk
          </div>
        )}
        {tab === "posts" && (
          <div className="toolbar">
            <div className="chips" role="group" title="Posts with these kinds of files on disk">
              {(
                [
                  ["video", "Videos"],
                  ["image", "Images"],
                  ["archive", "Archives"],
                  ["other", "Other"],
                ] as const
              ).map(([k, label]) => (
                <button key={k} className={`chip${kinds.includes(k) ? " on" : ""}`} onClick={() => toggleKind(k)}>
                  {label}
                </button>
              ))}
            </div>
            <div className="segmented" role="group">
              {(
                [
                  ["", "All"],
                  ["complete", "Complete"],
                  ["partial", "Partial"],
                ] as const
              ).map(([v, label]) => (
                <button key={v} className={query.state === v ? "on" : ""} onClick={() => setStateParam(v)}>
                  {label}
                </button>
              ))}
            </div>
            {hasHydrus && (
              <div className="segmented" role="group" title="Whether Hydrus has the post's files">
                {(
                  [
                    ["", "Any"],
                    ["in", "In Hydrus"],
                    ["out", "Not in Hydrus"],
                  ] as const
                ).map(([v, label]) => (
                  <button key={v} className={query.hydrus === v ? "on" : ""} onClick={() => setHydrusParam(v)}>
                    {label}
                  </button>
                ))}
              </div>
            )}
            <span className="num-range" title="Files on disk">
              Files
              <input type="number" min={0} placeholder="min" value={minF} onChange={(e) => setMinF(e.target.value)} />
              –
              <input type="number" min={0} placeholder="max" value={maxF} onChange={(e) => setMaxF(e.target.value)} />
            </span>
          </div>
        )}
        {tab === "posts" && posts.data && (
          <div className="muted small">
            {(posts.data.pages[0]?.total ?? 0).toLocaleString()} {posts.data.pages[0]?.total === 1 ? "post" : "posts"} with files on disk
          </div>
        )}
        {tab === "boorus" && posts.data && (
          <div className="muted small">
            {(posts.data.pages[0]?.total ?? 0).toLocaleString()} booru {posts.data.pages[0]?.total === 1 ? "file" : "files"} on disk
          </div>
        )}
      </header>
      </RevealHeader>

      {tab === "creators" && (
        <>
          {creators.isLoading && <div className="muted pad"><span className="spinner" /> Reading the library…</div>}
          {creators.isError && <div className="error">{String(creators.error)}</div>}
          {creators.data && list.length === 0 && <div className="empty">Nothing downloaded yet{q ? " matches that search" : ""}.</div>}
          <div className="grid creators">
            {list.map((lc) => (
              <CreatorCard
                key={`${lc.creator.site}:${lc.creator.service}:${lc.creator.id}`}
                c={lc.creator}
                followed={lc.followed}
                extra={
                  <div className="muted small">
                    {lc.posts.toLocaleString()} posts · {formatBytes(lc.bytes)}
                    {lc.lowqFiles > 0 && <span className="warn-text"> · {lc.lowqFiles} LQ</span>}
                    <div>
                      {lc.creator.site} · last download {formatRelative(lc.lastDownload)}
                    </div>
                  </div>
                }
              />
            ))}
          </div>
        </>
      )}

      {tab !== "creators" && (
        <>
          {posts.isLoading && <div className="muted pad"><span className="spinner" /> Reading the library…</div>}
          {posts.isError && <div className="error">{String(posts.error)}</div>}
          {posts.data && postItems.length === 0 && (
            <div className="empty">Nothing downloaded yet{q || (tab === "boorus" && booruKind) ? " matches that search" : ""}.</div>
          )}
          <div className="grid posts">
            {postItems.map((lp) =>
              lp.booru ? (
                <BooruLibraryCard
                  key={`${lp.post.site}:${lp.post.service}:${lp.post.creatorId}:${lp.post.id}`}
                  lp={lp as typeof lp & { booru: NonNullable<typeof lp.booru> }}
                  showCreator
                  onView={() => {
                    const i = booruItems.indexOf(lp as (typeof booruItems)[number]);
                    if (i >= 0) viewAt(i);
                  }}
                />
              ) : (
              <PostCard
                key={`${lp.post.site}:${lp.post.service}:${lp.post.creatorId}:${lp.post.id}`}
                post={lp.post}
                state={lp.state ?? undefined}
                showCreator
              />
              ),
            )}
          </div>
          {posts.isFetchNextPageError && (
            <button type="button" className="small" onClick={() => void posts.fetchNextPage({ cancelRefetch: false })}>
              Retry loading more
            </button>
          )}
          <InfiniteSentinel
            onVisible={() => {
              if (posts.hasNextPage && !posts.isFetching && !posts.isFetchNextPageError) {
                void posts.fetchNextPage({ cancelRefetch: false });
              }
            }}
            disabled={!posts.hasNextPage || posts.isFetching || posts.isFetchNextPageError}
            version={posts.data?.pages.length}
            rootSelector=".content"
          />
          {viewing != null && viewerItems[viewing] && (
            <MediaViewer
              key={galleryKey}
              items={viewerItems}
              index={viewing}
              onIndex={setViewing}
              onClose={() => setViewing(null)}
              onDeleted={() => {
                setViewing(null);
                refreshLibrary(qc);
              }}
              onTagSearch={tab === "boorus" ? (tag) => setQ(tag.replace(/_/g, " ").trim()) : undefined}
              gallery={{
                hasMore: posts.hasNextPage,
                loadedPages: posts.data?.pages.length ?? 0,
                fetchMore: async () => (await posts.fetchNextPage({ cancelRefetch: false, throwOnError: true })).data?.pages.length ?? 0,
              }}
            />
          )}
        </>
      )}
    </div>
  );
}

function localStorageGet(k: string): string | null {
  try {
    return localStorage.getItem(k);
  } catch {
    return null;
  }
}
function localStorageSet(k: string, v: string) {
  try {
    localStorage.setItem(k, v);
  } catch {
    /* ignore */
  }
}

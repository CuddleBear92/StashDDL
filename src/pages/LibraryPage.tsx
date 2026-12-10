import { useEffect, useState } from "react";
import { useUrlState } from "../lib/urlState";
import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type LibraryQuery, type SiteId } from "../lib/api";
import { CreatorPicker, type Pick } from "../components/CreatorPicker";
import { useTauriEvent } from "../lib/events";
import { formatBytes, formatRelative } from "../lib/media";
import { useSites } from "../lib/site";
import { CreatorCard } from "../components/CreatorCard";
import { BooruLibraryCard, useBoorus } from "../components/Boorus";
import { PostCard } from "../components/PostCard";
import { InfiniteSentinel } from "../components/InfiniteSentinel";

type Tab = "creators" | "posts";

function useDebounced<T>(v: T, ms = 250): T {
  const [d, setD] = useState(v);
  useEffect(() => {
    const t = setTimeout(() => setD(v), ms);
    return () => clearTimeout(t);
  }, [v, ms]);
  return d;
}

/** Everything downloaded, followed or not. */
export function LibraryPage() {
  const qc = useQueryClient();
  const sites = useSites();
  const [tab, setTab] = useState<Tab>(() => (localStorageGet("libraryTab") as Tab) || "creators");
  // Search and filters live in the URL, so coming back here restores them.
  const [siteParam, setSiteParam] = useUrlState("site", "all");
  const site = siteParam as SiteId | "all";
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
  const creatorSite = site.startsWith("booru:") ? "all" : site;
  const creators = useQuery({
    queryKey: ["libraryCreators", creatorSite, dq, sort],
    queryFn: () => api.libraryCreators(creatorSite, dq, sort),
    enabled: tab === "creators",
  });
  // Posts tab filters, all in the URL.
  const [inc, setInc] = useUrlState("inc");
  const [exc, setExc] = useUrlState("exc");
  const [kindsParam, setKinds] = useUrlState("kinds");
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
    site: site === "all" ? null : site,
    q: dq,
    include: split(inc),
    exclude: split(exc),
    kinds,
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
    enabled: tab === "posts",
  });
  const posts = useInfiniteQuery({
    queryKey: ["libraryPosts", query],
    queryFn: ({ pageParam }) => api.libraryPosts(query, pageParam),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
    enabled: tab === "posts",
  });
  const postItems = posts.data?.pages.flatMap((p) => p.items) ?? [];
  const list = creators.data ?? [];
  const totals = list.reduce((a, c) => ({ bytes: a.bytes + c.bytes, files: a.files + c.files, posts: a.posts + c.posts }), {
    bytes: 0,
    files: 0,
    posts: 0,
  });

  return (
    <div className="page">
      <header className="page-head">
        <h1>Downloaded</h1>
        <div className="tabs">
          <button className={tab === "creators" ? "active" : ""} onClick={() => setTab("creators")}>
            Creators
          </button>
          <button className={tab === "posts" ? "active" : ""} onClick={() => setTab("posts")}>
            Posts
          </button>
        </div>
        <div className="toolbar">
          <input
            className="search"
            placeholder={tab === "creators" ? "Search downloaded creators…" : "Search titles, text, tags, creators…"}
            value={q}
            onChange={(e) => setQ(e.target.value)}
          />
          <select value={site} onChange={(e) => setSite(e.target.value as SiteId | "all")}>
            <option value="all">All sites</option>
            {sites.data?.map((s) => (
              <option key={s.id} value={s.id}>
                {s.label}
              </option>
            ))}
            {tab === "posts" && !!libBoorus.data?.length && (
              <optgroup label="Boorus">
                {libBoorus.data.map((k) => (
                  <option key={k} value={`booru:${k}`}>
                    {boorus.label(k)}
                  </option>
                ))}
              </optgroup>
            )}
          </select>
          {tab === "posts" && (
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
      </header>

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

      {tab === "posts" && (
        <>
          {posts.isLoading && <div className="muted pad"><span className="spinner" /> Reading the library…</div>}
          {posts.isError && <div className="error">{String(posts.error)}</div>}
          {posts.data && postItems.length === 0 && <div className="empty">Nothing downloaded yet{q ? " matches that search" : ""}.</div>}
          <div className="grid posts">
            {postItems.map((lp) =>
              lp.booru ? (
                <BooruLibraryCard
                  key={`${lp.post.site}:${lp.post.service}:${lp.post.creatorId}:${lp.post.id}`}
                  lp={lp as typeof lp & { booru: NonNullable<typeof lp.booru> }}
                  showCreator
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
          <InfiniteSentinel
            onVisible={() => posts.hasNextPage && !posts.isFetchingNextPage && posts.fetchNextPage()}
            disabled={!posts.hasNextPage}
          />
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

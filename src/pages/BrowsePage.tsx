import { useLocation, useNavigate, useParams } from "react-router-dom";
import { canGoBack, useBackspace } from "../lib/useBackspace";
import { useEffect, useMemo, useRef, useState } from "react";
import { useUrlState } from "../lib/urlState";
import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, uniquePages, type SiteId } from "../lib/api";
import { useDebounced } from "../lib/useDebounced";
import { AllCreatorsPage } from "./AllSitesPages";
import { isSiteId, useSite } from "../lib/site";
import { formatRelative } from "../lib/media";
import { pagedProgress, useIndexStatus } from "../lib/indexStatus";
import { CreatorCard } from "../components/CreatorCard";
import { InfiniteSentinel } from "../components/InfiniteSentinel";

export function BrowsePage() {
  const { site: raw } = useParams();
  if (raw === "all") return <AllCreatorsPage />;
  return <SiteBrowsePage key={raw} site={isSiteId(raw) ? raw : "kemono"} />;
}

function SiteBrowsePage({ site }: { site: SiteId }) {
  const info = useSite(site);
  // Search and filters live in the URL, so going back here restores them.
  const [urlQ, setUrlQ] = useUrlState("q");
  const [q, setQ] = useState(urlQ);
  const [service, setService] = useUrlState("service");
  const [sort, setSort] = useUrlState("sort", "favorited");
  const dq = useDebounced(q);
  useEffect(() => setUrlQ(dq), [dq, setUrlQ]);
  // A search opened from elsewhere (a booru tag's menu) fills the box.
  useEffect(() => {
    if (urlQ !== dq) setQ(urlQ);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [urlQ]);
  // Opened from a booru tag's menu: Backspace goes back there.
  const goBack = useNavigate();
  const opened = useLocation().state as { back?: boolean } | null;
  useBackspace(() => {
    if (canGoBack() && opened?.back) goBack(-1);
  });
  // Focus the search box without scrolling it into view (which would undo
  // the restored scroll position when coming back to the list).
  const searchBox = useRef<HTMLInputElement>(null);
  useEffect(() => searchBox.current?.focus({ preventScroll: true }), []);
  const qc = useQueryClient();

  const subs = useQuery({ queryKey: ["subscriptions"], queryFn: api.subscriptions });
  const followed = useMemo(
    () => new Set((subs.data ?? []).map((s) => `${s.site}:${s.service}:${s.creatorId}`)),
    [subs.data],
  );
  const index = useIndexStatus();
  const idx = index.data?.find((i) => i.site === site);
  const refresh = useMutation({
    mutationFn: () => api.refreshIndex(site),
    onSettled: () => qc.invalidateQueries({ queryKey: ["indexStatus"] }),
  });

  const creators = useInfiniteQuery({
    queryKey: ["creators", site, dq, service, sort],
    queryFn: ({ pageParam }) =>
      api.searchCreators(site, { q: dq, service: service || undefined, sort, offset: pageParam, limit: 60 }),
    initialPageParam: 0,
    getNextPageParam: (last) => (last.hasMore ? last.nextOffset : undefined),
  });
  const items = uniquePages(creators.data?.pages, (c) => `${c.service}:${c.id}`);
  const total = creators.data?.pages[0]?.total;

  return (
    <div className="page">
      <header className="page-head">
        <h1>{info?.label ?? site} creators</h1>
        <div className="toolbar">
          <input
            className="search"
            placeholder="Search name or id…"
            value={q}
            onChange={(e) => setQ(e.target.value)}
            ref={searchBox}
          />
          <select value={service} onChange={(e) => setService(e.target.value)}>
            <option value="">All services</option>
            {info?.services.filter((s) => !info.hiddenServices.includes(s)).map((s) => (
              <option key={s} value={s}>
                {s}
              </option>
            ))}
          </select>
          <select value={sort} onChange={(e) => setSort(e.target.value)}>
            <option value="favorited">Most favorited</option>
            <option value="updated">Recently updated</option>
            <option value="indexed">Recently added</option>
            <option value="name">Name</option>
          </select>
        </div>
        <div className="muted small row gap">
          {total != null && <span>{total.toLocaleString()} matches</span>}
          {info && !info.hasCreatorIndex && idx && (
            <>
              <span
                title={`Browsing and search here ask ${info.label} directly. The local list is for All sites: it's loaded slowly in the background the first time (a couple of hours), then only what's new.`}
              >
                · local list for All sites: {pagedProgress(idx)}
                {idx.complete
                  ? `, updated ${formatRelative(idx.refreshedAt)}`
                  : idx.refreshing
                    ? ", loading in the background…"
                    : ", first load continues shortly"}
              </span>
              {idx.complete && (
                <button className="link" onClick={() => refresh.mutate()} disabled={idx.refreshing || refresh.isPending}>
                  {idx.refreshing || refresh.isPending ? "updating…" : "update now"}
                </button>
              )}
            </>
          )}
          {info?.hasCreatorIndex && idx && (
            <>
              <span>
                · local index: {idx.creators.toLocaleString()} creators, updated {formatRelative(idx.refreshedAt)}
              </span>
              <button className="link" onClick={() => refresh.mutate()} disabled={idx.refreshing || refresh.isPending}>
                {idx.refreshing || refresh.isPending ? "updating…" : "update now"}
              </button>
            </>
          )}
        </div>
      </header>
      {creators.isError && <div className="error">{String(creators.error)}</div>}
      {creators.isLoading && (
        <div className="muted pad">
          <span className="spinner" />{" "}
          {info?.hasCreatorIndex ? "Downloading the creator list (first run only)…" : "Loading…"}
        </div>
      )}
      <div className="grid creators">
        {items.map((c) => (
          <CreatorCard key={`${c.service}:${c.id}`} c={c} followed={followed.has(`${c.site}:${c.service}:${c.id}`)} />
        ))}
      </div>
      <InfiniteSentinel
        onVisible={() => creators.hasNextPage && !creators.isFetchingNextPage && creators.fetchNextPage()}
        disabled={!creators.hasNextPage}
      />
    </div>
  );
}

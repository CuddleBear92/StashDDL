import type { InfiniteData, QueryClient } from "@tanstack/react-query";
import type { BooruCachedGapRanges, BooruListed } from "./api";

export const booruGapKey = (site: string) => ["booruCachedGapRanges", site] as const;

/** Search returns after committing the metadata. Subtract just those known
 * IDs from already-loaded ranges. The unchanged cursors still point to
 * actual cached posts, so there's no need to rescan or repaginate a site. */
export async function applyBooruSearchToGaps(qc: QueryClient, posts: BooruListed[]) {
  const bySite = new Map<string, Set<bigint>>();
  for (const { booru, id } of posts) {
    if (!/^[1-9]\d{0,19}$/.test(id) || !qc.getQueryData(booruGapKey(booru))) continue;
    let ids = bySite.get(booru);
    if (!ids) bySite.set(booru, ids = new Set());
    ids.add(BigInt(id));
  }

  await Promise.all([...bySite].map(async ([site, cached]) => {
    const key = booruGapKey(site);
    const ids = [...cached].sort((a, b) => a < b ? -1 : a > b ? 1 : 0);
    let hit = false;
    const updatePage = (page: BooruCachedGapRanges): BooruCachedGapRanges => {
      let changed = false;
      let i = 0;
      const ranges = page.ranges.flatMap((range) => {
        let start = BigInt(range.startId);
        const end = BigInt(range.endId);
        while (i < ids.length && ids[i] < start) i++;
        if (i === ids.length || ids[i] > end) return [range];
        changed = true;
        const remaining = [];
        while (i < ids.length && ids[i] <= end) {
          const id = ids[i++];
          if (start < id) remaining.push({ ...range, startId: start.toString(), endId: (id - 1n).toString() });
          start = id + 1n;
        }
        if (start <= end) remaining.push({ ...range, startId: start.toString(), endId: range.endId });
        return remaining;
      });
      hit ||= changed;
      return changed ? { ...page, ranges } : page;
    };

    const current = qc.getQueryData<InfiniteData<BooruCachedGapRanges>>(key);
    if (!current) return;
    const pages = current.pages.map(updatePage);
    if (!hit) return;
    // A scan started before the search committed may still deliver stale IDs.
    await qc.cancelQueries({ queryKey: key, exact: true });
    qc.setQueryData<InfiniteData<BooruCachedGapRanges>>(key, (latest) => {
      if (!latest) return latest;
      return { ...latest, pages: latest === current ? pages : latest.pages.map(updatePage) };
    });
  }));
}

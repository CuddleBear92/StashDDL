import { useMemo } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, type TagCreator } from "./api";

/** A tag as a booru search term: no namespace (rating: kept), underscores, lowercase. */
export function tagKey(t: string) {
  const i = t.indexOf(":");
  const ns = i > 0 ? t.slice(0, i) : "";
  return (ns && ns !== "rating" ? t.slice(i + 1) : t).trim().replace(/\s+/g, "_").toLowerCase();
}

/** The creators known by their booru artist tags, by tag (a followed creator wins). */
export function useTagCreators(): Map<string, TagCreator> {
  // Under "subscriptions": following someone refreshes it.
  const q = useQuery({ queryKey: ["subscriptions", "tagCreators"], queryFn: api.booruTagCreators, staleTime: 60_000 });
  return useMemo(() => {
    const by = new Map<string, TagCreator>();
    for (const c of q.data ?? []) {
      const k = c.search.trim().replace(/\s+/g, "_");
      const cur = by.get(k);
      if (!cur || (c.followed && !cur.followed)) by.set(k, c);
    }
    return by;
  }, [q.data]);
}

/** The creator of a booru post by its tags, if one is known. */
export function postCreator(tags: string[], by: Map<string, TagCreator>): TagCreator | undefined {
  let known: TagCreator | undefined;
  for (const t of tags) {
    const c = by.get(tagKey(t));
    if (c?.followed) return c;
    known ??= c;
  }
  return known;
}

export function creatorRoute(c: TagCreator) {
  return `/c/${c.site}/${c.service}/${encodeURIComponent(c.creatorId)}`;
}

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type Post, type PostDownloadState } from "../lib/api";
import { useTauriEvent } from "../lib/events";

/** Download badges for posts of one creator. Refreshes as downloads finish.
 *  `checked` is how many of the first posts the states cover: while a newly
 *  loaded page is being looked up, only the earlier ones are. */
export function usePostStates(posts: Post[]): { states: Map<string, PostDownloadState>; checked: number } {
  const first = posts[0];
  const ids = posts.map((p) => p.id);
  const key = ["postStates", first?.site, first?.service, first?.creatorId, ids] as const;
  const qc = useQueryClient();
  const q = useQuery({
    queryKey: key,
    enabled: !!first,
    queryFn: async () => ({
      count: ids.length,
      states: await api.postStates({ siteId: first.site, service: first.service, creatorId: first.creatorId }, ids),
    }),
    // Keep badges for a growing page, not a different filter with the same
    // number of posts (or a different subset of the same creator).
    placeholderData: (previous, previousQuery) => {
      const old = previousQuery?.queryKey;
      const oldIds = old?.[4];
      return Array.isArray(oldIds) && key.slice(1, 4).every((v, i) => v === old?.[i + 1])
        && oldIds.every((id, i) => ids[i] === id) ? previous : undefined;
    },
  });
  useTauriEvent("download-status", () => qc.invalidateQueries({ queryKey: ["postStates"] }));
  useTauriEvent("downloads-changed", () => qc.invalidateQueries({ queryKey: ["postStates"] }));
  const states = new Map<string, PostDownloadState>();
  q.data?.states.forEach((s) => states.set(s.postId, s));
  return { states, checked: Math.min(q.data?.count ?? 0, ids.length) };
}

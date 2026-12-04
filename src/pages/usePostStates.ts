import { keepPreviousData, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type Post, type PostDownloadState } from "../lib/api";
import { useTauriEvent } from "../lib/events";

/** Download badges for posts of one creator. Refreshes as downloads finish.
 *  `checked` is how many of the first posts the states cover: while a newly
 *  loaded page is being looked up, only the earlier ones are. */
export function usePostStates(posts: Post[]): { states: Map<string, PostDownloadState>; checked: number } {
  const first = posts[0];
  const ids = posts.map((p) => p.id);
  const key = ["postStates", first?.site, first?.service, first?.creatorId, ids.length];
  const qc = useQueryClient();
  const q = useQuery({
    queryKey: key,
    enabled: !!first,
    queryFn: async () => ({
      count: ids.length,
      states: await api.postStates({ siteId: first.site, service: first.service, creatorId: first.creatorId }, ids),
    }),
    placeholderData: keepPreviousData,
  });
  useTauriEvent("download-status", () => qc.invalidateQueries({ queryKey: ["postStates"] }));
  useTauriEvent("downloads-changed", () => qc.invalidateQueries({ queryKey: ["postStates"] }));
  const states = new Map<string, PostDownloadState>();
  q.data?.states.forEach((s) => states.set(s.postId, s));
  return { states, checked: Math.min(q.data?.count ?? 0, ids.length) };
}

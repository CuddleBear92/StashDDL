import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type Post, type PostDownloadState } from "../lib/api";
import { useTauriEvent } from "../lib/events";

/** Download badges for posts of one creator. Refreshes as downloads finish. */
export function usePostStates(posts: Post[]) {
  const first = posts[0];
  const ids = posts.map((p) => p.id);
  const key = ["postStates", first?.site, first?.service, first?.creatorId, ids.length];
  const qc = useQueryClient();
  const q = useQuery({
    queryKey: key,
    enabled: !!first,
    queryFn: () => api.postStates({ siteId: first.site, service: first.service, creatorId: first.creatorId }, ids),
  });
  useTauriEvent("download-status", () => qc.invalidateQueries({ queryKey: ["postStates"] }));
  useTauriEvent("downloads-changed", () => qc.invalidateQueries({ queryKey: ["postStates"] }));
  const map = new Map<string, PostDownloadState>();
  q.data?.forEach((s) => map.set(s.postId, s));
  return map;
}

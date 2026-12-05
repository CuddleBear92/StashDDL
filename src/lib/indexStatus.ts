import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type IndexStatus } from "./api";
import { useTauriEvent } from "./events";

/** The local creator lists' state, kept fresh while a list is loading. */
export function useIndexStatus() {
  const qc = useQueryClient();
  useTauriEvent<string>("index-progress", () => qc.invalidateQueries({ queryKey: ["indexStatus"] }));
  return useQuery({ queryKey: ["indexStatus"], queryFn: api.indexStatus });
}

/** "12,350 of 51,138 creators loaded" for a list loaded page by page. */
export function pagedProgress(idx: IndexStatus): string {
  const of = idx.total ? ` of ${idx.total.toLocaleString()}` : "";
  return `${idx.creators.toLocaleString()}${of} creators`;
}

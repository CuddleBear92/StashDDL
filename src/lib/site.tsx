import { createContext, useContext } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, type SiteId, type SiteInfo } from "./api";

export const SITE_IDS: SiteId[] = ["kemono", "coomer", "cumst"];

export function isSiteId(s: string | undefined): s is SiteId {
  return !!s && (SITE_IDS as string[]).includes(s);
}

export function useSites() {
  return useQuery({ queryKey: ["sites"], queryFn: api.sites, staleTime: Infinity });
}

export function useSite(id: SiteId): SiteInfo | undefined {
  return useSites().data?.find((s) => s.id === id);
}

/** Site last picked in the sidebar; pages fall back to it. */
export const CurrentSiteContext = createContext<{ site: SiteId; setSite: (s: SiteId) => void }>({
  site: "kemono",
  setSite: () => {},
});

export const useCurrentSite = () => useContext(CurrentSiteContext);

export function siteUrl(info: SiteInfo | undefined, path: string): string {
  return `${info?.baseUrl ?? ""}${path}`;
}

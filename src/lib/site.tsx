import { createContext, useContext } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, type SiteId, type SiteInfo } from "./api";

export const SITE_IDS: SiteId[] = ["kemono", "coomer", "cumst", "pawchive"];

/** Site names, for places that can't wait for the site list. */
export const SITE_LABELS: Record<SiteId, string> = { kemono: "Kemono", coomer: "Coomer", cumst: "Cum.st", pawchive: "Pawchive" };

export function isSiteId(s: string | undefined): s is SiteId {
  return !!s && (SITE_IDS as string[]).includes(s);
}

/** What Browse shows: one site, or all active sites merged. */
export type Source = SiteId | "all";

export function isSource(s: string | undefined): s is Source {
  return s === "all" || isSiteId(s);
}

export function useSites() {
  return useQuery({ queryKey: ["sites"], queryFn: api.sites, staleTime: Infinity });
}

/** Sites switched on in Settings (all of them until the list has loaded). */
export function useEnabledSites(): SiteId[] {
  const sites = useSites();
  return sites.data ? sites.data.filter((s) => s.enabled).map((s) => s.id) : SITE_IDS;
}

export function useSite(id: SiteId): SiteInfo | undefined {
  return useSites().data?.find((s) => s.id === id);
}

/** Site last picked in the sidebar; pages fall back to it. */
export const CurrentSiteContext = createContext<{ site: Source; setSite: (s: Source) => void }>({
  site: "kemono",
  setSite: () => {},
});

export const useCurrentSite = () => useContext(CurrentSiteContext);

export function siteUrl(info: SiteInfo | undefined, path: string): string {
  return `${info?.baseUrl ?? ""}${path}`;
}

/** Path of a creator's page on the site itself (cum.st uses a different scheme). */
export function creatorPath(site: SiteId, service: string, id: string): string {
  return site === "cumst" ? `/creators/${service}/${id}` : `/${service}/user/${id}`;
}

/** A booru post's download id, "booru-{key}-{id}": its booru and post id
 * (keys may have dashes: booru.org boards are "borg-{name}"). */
export function booruPostOf(postId: string | undefined): { key: string; id: string } | null {
  const m = postId?.match(/^booru-([a-z0-9_-]+)-([A-Za-z0-9]+)$/);
  return m ? { key: m[1], id: m[2] } : null;
}

/** Path of a post or DM on the site itself. */
export function postPath(site: SiteId, service: string, creatorId: string, postId: string): string {
  if (postId.startsWith("dm-")) return `/creators/${service}/${creatorId}/dm/${postId.slice(3)}`;
  return site === "cumst" ? `/creators/${service}/${creatorId}/post/${postId}` : `/${service}/user/${creatorId}/post/${postId}`;
}

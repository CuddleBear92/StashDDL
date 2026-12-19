import type { Settings } from "./api";
import { isSiteId, isSource, type Source } from "./site";

const KEY = "last-page";
const APP_ORIGIN = "https://stashddl.invalid";
const SECTIONS = new Set(["/", "/following", "/downloads", "/accounts", "/settings", "/blacklist", "/library", "/boorus"]);

export function routeSite(pathname: string): Source | undefined {
  const [kind, site] = pathname.split("/").slice(1);
  if ((kind === "browse" || kind === "feed" || kind === "files") && isSource(site)) return site;
  if ((kind === "c" || kind === "p") && isSiteId(site)) return site;
}

type LaunchSettings = Pick<Settings, "rememberLastPage" | "disabledSites">;

export function validLastPage(value: string | null, disabledSites: string[]): string | null {
  if (!value?.startsWith("/") || value.startsWith("//") || value.includes("\\")) return null;
  try {
    const url = new URL(value, APP_ORIGIN);
    if (url.origin !== APP_ORIGIN) return null;
    const path = url.pathname.replace(/\/$/, "") || "/";
    const source = routeSite(path);
    const isDetail = /^\/c\/[^/]+\/[^/]+\/[^/]+$|^\/p\/[^/]+\/[^/]+\/[^/]+\/[^/]+$/.test(path);
    const isBrowse = /^\/(browse|feed|files)\/[^/]+$/.test(path);
    if (!SECTIONS.has(path) && (!source || disabledSites.includes(source) || !(isDetail || isBrowse))) return null;
    // Decode here to reject broken percent-escapes rather than send them to the router.
    decodeURI(url.pathname);
    return url.pathname + url.search + url.hash;
  } catch {
    return null;
  }
}

export function startupPage(settings: LaunchSettings): string | null {
  if (!settings.rememberLastPage) return null;
  try {
    return validLastPage(localStorage.getItem(KEY), settings.disabledSites);
  } catch {
    return null;
  }
}

export function rememberPage(page: string, settings: LaunchSettings) {
  try {
    if (!settings.rememberLastPage) {
      localStorage.removeItem(KEY);
      return;
    }
    const valid = validLastPage(page, settings.disabledSites);
    if (valid) localStorage.setItem(KEY, valid);
  } catch {
    /* Local storage is optional. */
  }
}

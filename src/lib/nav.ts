import { useCallback } from "react";
import { useLocation, useNavigate, type Location } from "react-router-dom";

export function appCreatorPath(site: string, service: string, creatorId: string): string {
  return `/c/${site}/${service}/${encodeURIComponent(creatorId)}`;
}

export function appPostPath(site: string, service: string, creatorId: string, postId: string): string {
  return `/p/${site}/${service}/${encodeURIComponent(creatorId)}/${encodeURIComponent(postId)}`;
}

/**
 * "Up" navigation. A link to a creator or post carries the page it was
 * opened from (its path with the search and filters in the URL, its own
 * state, and where it sat in the history). Going up returns there: with the
 * browser's back when that page is the previous entry, else by opening it
 * again with its filters and scroll position.
 */
export interface From {
  path: string;
  idx: number;
  state: unknown;
}

export interface NavState {
  from?: From;
  /** Opened from memory (a sidebar tab, going up): restore its scroll position. */
  restore?: boolean;
  [k: string]: unknown;
}

const historyIdx = () => (window.history.state as { idx?: number } | null)?.idx ?? 0;

export function fromHere(loc: Location): From {
  return { path: loc.pathname + loc.search, idx: historyIdx(), state: loc.state };
}

/** State for a link opened from the current page. */
export function useLinkState(extra?: Record<string, unknown>): NavState {
  const loc = useLocation();
  return { ...extra, from: fromHere(loc) };
}

/** The page this one was opened from, if any. */
export function useFrom(): From | undefined {
  return (useLocation().state as NavState | null)?.from;
}

/** Open a remembered page again, restoring its scroll position. */
export function reopen(nav: ReturnType<typeof useNavigate>, path: string, state: unknown) {
  nav(path, { state: { ...((state as object | null) ?? {}), restore: true } });
}

/**
 * Go up to the page this one was opened from, or to `fallback` (opened
 * fresh) when there's none, or when `accept` rejects it.
 */
export function useGoUp() {
  const nav = useNavigate();
  const loc = useLocation();
  return useCallback(
    (fallback: string, accept?: (fromPath: string) => boolean) => {
      const from = (loc.state as NavState | null)?.from;
      if (from && (!accept || accept(from.path))) {
        if (historyIdx() - 1 === from.idx) nav(-1);
        else reopen(nav, from.path, from.state);
      } else {
        nav(fallback, { state: { from: fromHere(loc) } });
      }
    },
    [nav, loc],
  );
}

// ---- remembered places per sidebar section ------------------------------------

const places = new Map<string, { path: string; state: unknown }>();

/** Sections a location belongs to: its site tab, and its sidebar entry. */
function sections(pathname: string): string[] {
  const m = pathname.match(/^\/(browse|feed|files|c|p)\/([^/]+)/);
  if (m) {
    const [, kind, site] = m;
    const out = [`site:${site}`];
    if (kind === "browse") out.push(`browse:${site}`);
    if (kind === "feed" || kind === "files") out.push(`${kind}:${site}`);
    return out;
  }
  return [`page:${pathname}`];
}

export function rememberPlace(loc: Location) {
  for (const s of sections(loc.pathname)) {
    places.set(s, { path: loc.pathname + loc.search, state: loc.state });
  }
}

/** Where a sidebar entry leads: the last place visited in its section. */
export function place(section: string, fallback: string): { path: string; state: unknown } {
  return places.get(section) ?? { path: fallback, state: null };
}

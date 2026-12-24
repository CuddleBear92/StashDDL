import { useEffect } from "react";
import type { SiteId } from "./api";

/** Put text on the clipboard. */
export async function copyText(text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
    return;
  } catch {
    /* fall back below */
  }
  const t = document.createElement("textarea");
  t.value = text;
  t.style.position = "fixed";
  t.style.opacity = "0";
  document.body.appendChild(t);
  t.select();
  document.execCommand("copy");
  t.remove();
}

const encodePart = (part: string) => encodeURIComponent(part).replace(/[!'()*]/g,
  c => "%" + c.charCodeAt(0).toString(16).toUpperCase());

/** Stable app links never contain a user's local paths, tokens or custom site base URL. */
export function appPageLink(site: SiteId, service: string, creatorId: string, postId?: string): string {
  const parts = postId === undefined ? [site, service, creatorId] : [site, service, creatorId, postId];
  return `argonaut://${postId === undefined ? "creator" : "post"}/${parts.map(encodePart).join("/")}`;
}

export interface PageLinks { app: string; site: string | null }
export function choosePageLink(links: PageLinks, preferSite: boolean): string | null {
  return preferSite ? links.site : links.app;
}

// URLs of open pages, newest last: a post shown over a creator page wins.
const links: PageLinks[] = [];

export function usePageLink(app: string, site: string | null) {
  useEffect(() => {
    const entry = { app, site };
    links.push(entry);
    return () => {
      const i = links.indexOf(entry);
      if (i >= 0) links.splice(i, 1);
    };
  }, [app, site]);
}

export function currentPageLink(preferSite: boolean): string | null {
  const page = links[links.length - 1];
  return page ? choosePageLink(page, preferSite) : null;
}

/** A URL in pasted text (the first one), if any. */
export function urlIn(text: string): string | null {
  const m = text.trim().match(/(?:https?|argonaut|stashddl):\/\/[^\s<>"']+/i);
  if (m) return m[0];
  // Bare "patreon.com/…" without the scheme.
  const bare = text.trim().match(/^(?:www\.)?[a-z0-9-]+(?:\.[a-z0-9-]+)+\/[^\s]*$/i);
  return bare ? `https://${bare[0]}` : null;
}

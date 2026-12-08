import { useEffect } from "react";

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

// The site URLs of the open pages, newest last: Ctrl+C with nothing
// selected copies the newest (a post shown over a page wins).
const links: { url: string }[] = [];

/** Ctrl+C (nothing selected) copies `url` while this page is open. */
export function usePageLink(url: string | null) {
  useEffect(() => {
    if (!url) return;
    const entry = { url };
    links.push(entry);
    return () => {
      const i = links.indexOf(entry);
      if (i >= 0) links.splice(i, 1);
    };
  }, [url]);
}

export function currentPageLink(): string | null {
  return links[links.length - 1]?.url ?? null;
}

/** A URL in pasted text (the first one), if any. */
export function urlIn(text: string): string | null {
  const m = text.trim().match(/https?:\/\/[^\s<>"']+/i);
  if (m) return m[0];
  // Bare "patreon.com/…" without the scheme.
  const bare = text.trim().match(/^(?:www\.)?[a-z0-9-]+(?:\.[a-z0-9-]+)+\/[^\s]*$/i);
  return bare ? `https://${bare[0]}` : null;
}

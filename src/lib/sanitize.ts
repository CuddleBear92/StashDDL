import DOMPurify from "dompurify";
import { remote } from "./media";
import type { PostDescription, SiteId } from "./api";

export function selectPostDescription(
  primary: PostDescription, alternatives: readonly PostDescription[],
  baseUrl: (site: SiteId) => string, showVideos: boolean,
) {
  for (const candidate of [primary, ...alternatives]) {
    const html = candidate.html ? sanitizePostHtml(candidate.html, baseUrl(candidate.site), showVideos) : null;
    if (html || candidate.text.trim()) return { ...candidate, html, fallback: candidate !== primary };
  }
  return null;
}

/**
 * Post bodies are untrusted HTML from third-party sites. They are rendered
 * inside a Tauri window that can call native commands, so they must be
 * sanitized: no scripts, no event handlers, no forms or frames.
 */
export function sanitizePostHtml(html: string, baseUrl: string, showVideos = true): string {
  const clean = DOMPurify.sanitize(html, {
    FORBID_TAGS: ["style", "form", "input", "button", "iframe", "object", "embed", "script"],
    FORBID_ATTR: ["style", "srcset"],
    ALLOW_DATA_ATTR: false,
    RETURN_DOM: true,
  }) as unknown as HTMLElement;
  // Relative links/images (e.g. Kemono's "/data/...") point at the site.
  clean.querySelectorAll("a[href]").forEach((a) => {
    const href = a.getAttribute("href") ?? "";
    try {
      a.setAttribute("href", new URL(href, baseUrl).toString());
    } catch {
      a.removeAttribute("href");
    }
    a.setAttribute("rel", "noreferrer noopener");
  });
  clean.querySelectorAll("img[src]").forEach((img) => {
    const src = img.getAttribute("src") ?? "";
    try {
      img.setAttribute("src", remote(new URL(src, baseUrl).toString()));
      img.setAttribute("loading", "lazy");
    } catch {
      img.remove();
    }
  });
  // Tauri's main webview must not open a remote media connection itself.
  clean.querySelectorAll("video[src], source[src], track[src], audio[src], video[poster]").forEach((element) => {
    for (const name of ["src", "poster"]) {
      const value = element.getAttribute(name);
      if (!value) continue;
      try {
        element.setAttribute(name, remote(new URL(value, baseUrl).toString()));
      } catch {
        element.removeAttribute(name);
      }
    }
  });
  // Video in the post text is manual-only, separate from file previews.
  clean.querySelectorAll("video").forEach((video) => {
    if (!showVideos) {
      video.remove();
      return;
    }
    video.removeAttribute("autoplay");
    video.setAttribute("preload", "none");
    video.setAttribute("controls", "");
  });
  // Empty formatting (including <br> and &nbsp;) must not create a
  // description panel. Textless media is still a description.
  const visibleText = clean.textContent?.replace(/[\u200B\u200C\u200D]/g, "").trim();
  const hasMedia = clean.querySelector(
    "img[src], video[src], video[poster], video source[src], audio[controls][src], audio[controls] source[src], svg :is(path, rect, circle, ellipse, line, polyline, polygon, use)",
  );
  return visibleText || hasMedia ? clean.innerHTML : "";
}

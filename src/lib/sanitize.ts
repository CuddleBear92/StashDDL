import DOMPurify from "dompurify";

/**
 * Post bodies are untrusted HTML from third-party sites. They are rendered
 * inside a Tauri window that can call native commands, so they must be
 * sanitized: no scripts, no event handlers, no forms or frames.
 */
export function sanitizePostHtml(html: string, baseUrl: string): string {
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
      img.setAttribute("src", new URL(src, baseUrl).toString());
      img.setAttribute("loading", "lazy");
    } catch {
      img.remove();
    }
  });
  return clean.innerHTML;
}

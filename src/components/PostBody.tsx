import { appPostPath } from "../lib/nav";
import { useEffect, useMemo, useRef } from "react";
import { useNavigate } from "react-router-dom";
import { useQuery } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type SiteId } from "../lib/api";

export interface LinkTarget {
  site: SiteId;
  service: string;
  creatorId: string;
  postId: string;
}

const URL_RE = /https?:\/\/[^\s<>"')\]]+/g;

/** Plain text with URLs turned into links. */
function linkify(text: string): (string | { url: string })[] {
  const out: (string | { url: string })[] = [];
  let last = 0;
  for (const m of text.matchAll(URL_RE)) {
    const url = m[0].replace(/[.,!?;:]+$/, "");
    out.push(text.slice(last, m.index));
    out.push({ url });
    last = (m.index ?? 0) + url.length;
  }
  out.push(text.slice(last));
  return out;
}

/** Browser fallback for ordinary Gofile share pages, not API/CDN links. */
export function gofileShareLinks(post: { html: string | null; text: string; embed?: { url: string } | null }): string[] {
  const urls = linkify(post.text).flatMap((part) => typeof part === "string" ? [] : [part.url]);
  if (post.html && /gofile\.io/i.test(post.html)) {
    const template = document.createElement("template");
    template.innerHTML = post.html;
    for (const anchor of template.content.querySelectorAll("a[href]")) {
      urls.push(anchor.getAttribute("href") ?? "");
    }
  }
  if (post.embed?.url) urls.push(post.embed.url);
  const links = new Set<string>();
  for (const url of urls) {
    let parsed: URL;
    try {
      parsed = new URL(url.startsWith("//") ? `https:${url}` : url);
    } catch {
      continue;
    }
    if (!["http:", "https:"].includes(parsed.protocol) ||
      !["gofile.io", "www.gofile.io"].includes(parsed.host) ||
      parsed.username || parsed.password || !/^\/d\/[a-z0-9-]+\/?$/i.test(parsed.pathname)) continue;
    // Keep file selection, but do not forward arbitrary query strings or fragments from posts.
    const file = /^#[a-z0-9-]+$/i.test(parsed.hash) ? parsed.hash : "";
    links.add(`https://gofile.io${parsed.pathname.replace(/\/$/, "")}${file}`);
  }
  return [...links];
}

const postRoute = (t: LinkTarget) =>
  appPostPath(t.site, t.service, t.creatorId, t.postId);

/**
 * A post's body (sanitized HTML or plain text). Links that point at another
 * post (Patreon, Fanbox, OnlyFans, … or one of our sites) are resolved to the
 * same post here and open in the app; Ctrl/⌘- or middle-click opens the
 * original in the browser.
 */
export function PostBody({
  html,
  text,
  site,
  creatorId,
}: {
  html: string | null;
  text: string;
  site: SiteId;
  creatorId: string;
}) {
  const ref = useRef<HTMLElement>(null);
  const nav = useNavigate();
  const parts = useMemo(() => (!html && text.trim() ? linkify(text) : null), [html, text]);

  // Every link in the body, in order.
  const urls = useMemo(() => {
    if (html) {
      const doc = new DOMParser().parseFromString(html, "text/html");
      return Array.from(doc.querySelectorAll("a[href]"))
        .map((a) => a.getAttribute("href") ?? "")
        .filter((u) => /^https?:/.test(u));
    }
    return (parts ?? []).flatMap((p) => (typeof p === "string" ? [] : [p.url]));
  }, [html, parts]);

  const resolved = useQuery({
    queryKey: ["resolveLinks", site, creatorId, urls],
    queryFn: () => api.resolveLinks(site, creatorId, urls),
    enabled: urls.length > 0,
    staleTime: Infinity,
  });
  const targets = useMemo(
    () => new Map((resolved.data ?? []).filter((r) => r.target).map((r) => [r.url, r.target!])),
    [resolved.data],
  );

  // Mark resolved links in the rendered body.
  useEffect(() => {
    ref.current?.querySelectorAll<HTMLAnchorElement>("a[href]").forEach((a) => {
      const t = targets.get(a.getAttribute("href") ?? "");
      a.classList.toggle("inapp-link", !!t);
      a.title = t ? `Opens ${t.service} post ${t.postId} here · Ctrl-click for the original` : a.href;
    });
  }, [targets, html, parts]);

  const onClick = async (e: React.MouseEvent) => {
    const a = (e.target as HTMLElement).closest("a");
    const href = a?.getAttribute("href");
    if (!a || !href) return;
    e.preventDefault();
    if (e.ctrlKey || e.metaKey) return openUrl(href);
    let t = targets.get(href);
    if (!t && !resolved.isFetched) {
      // Clicked before the batch finished: resolve just this one.
      t = (await api.resolveLinks(site, creatorId, [href]))[0]?.target ?? undefined;
    }
    if (t) nav(postRoute(t));
    else openUrl(href);
  };
  const onAux = (e: React.MouseEvent) => {
    const href = (e.target as HTMLElement).closest("a")?.getAttribute("href");
    if (e.button === 1 && href) {
      e.preventDefault();
      openUrl(href);
    }
  };

  if (html) {
    return (
      <article
        ref={ref}
        className="post-body"
        dangerouslySetInnerHTML={{ __html: html }}
        onClick={onClick}
        onAuxClick={onAux}
      />
    );
  }
  if (!parts) return null;
  return (
    <article ref={ref} className="post-body pre" onClick={onClick} onAuxClick={onAux}>
      {parts.map((p, i) =>
        typeof p === "string" ? (
          p
        ) : (
          <a key={i} href={p.url} rel="noreferrer noopener">
            {p.url}
          </a>
        ),
      )}
    </article>
  );
}

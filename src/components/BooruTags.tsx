import { appCreatorPath } from "../lib/nav";
import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useLocation, useNavigate } from "react-router-dom";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type BooruPost } from "../lib/api";
import { notify } from "./Toasts";
import { tagKey, useTagCreators } from "../lib/tagCreators";

/** A tag's namespace for its colour. */
function tagKind(t: string) {
  const i = t.indexOf(":");
  return i > 0 ? t.slice(0, i) : "";
}

/** The order namespaces are listed in; others follow, then rating, then plain tags. */
const NS_ORDER = ["creator", "artist", "series", "copyright", "character", "species", "lore", "meta"];
function nsRank(t: string) {
  const k = tagKind(t);
  if (!k) return 1000;
  if (k === "rating") return 900;
  const i = NS_ORDER.indexOf(k);
  return i < 0 ? 500 : i;
}
/** Namespaced tags first (grouped by namespace), plain tags after; each group A–Z. */
function sortTags(tags: string[]) {
  return [...tags].sort((a, b) => nsRank(a) - nsRank(b) || a.localeCompare(b));
}
/** A tag without its namespace, for matching the same tag across boorus. */
function bare(t: string) {
  const k = tagKind(t);
  const b = (k && k !== "rating" ? t.slice(k.length + 1) : t).toLowerCase().replace(/_/g, " ").trim();
  return b;
}

/** A tag as typed in a booru search: no namespace (rating: kept), underscores. */
export function tagForSearch(t: string) {
  const k = tagKind(t);
  const name = k && k !== "rating" ? t.slice(k.length + 1) : t;
  return name.trim().replace(/\s+/g, "_");
}

/** A tag as a name to look a creator up by on the mirror sites. */
function tagAsName(t: string) {
  const k = tagKind(t);
  return (k && k !== "rating" ? t.slice(k.length + 1) : t).replace(/_/g, " ").trim();
}

/** Booru tags you can act on: a click searches the boorus for the tag; the
 *  right-click menu adds or excludes it in the current booru search, or
 *  looks the name up on the mirror sites. */
function TagChips({ tags, title, onTagSearch, onTagMenuOpen }: {
  tags: string[]; title?: (t: string) => string | undefined;
  onTagSearch?: (tag: string) => void; onTagMenuOpen?: (open: boolean) => void;
}) {
  const navigate = useNavigate();
  const location = useLocation();
  const [menu, setMenu] = useState<{ tag: string; x: number; y: number } | null>(null);
  const menuBox = useRef<HTMLDivElement>(null);
  const hasMenu = !!menu;
  useEffect(() => {
    if (!hasMenu || !onTagMenuOpen) return;
    onTagMenuOpen(true);
    return () => onTagMenuOpen(false);
  }, [hasMenu, onTagMenuOpen]);
  // Tags that are a mirror-site creator's artist tag: ✓ when followed.
  const creators = useTagCreators();
  const params = new URLSearchParams(location.search);
  const onBoorus = location.pathname === "/boorus";
  const current = onBoorus ? (params.get("q") ?? "").trim() : "";
  const searchBoorus = (q: string) => {
    const next = new URLSearchParams(onBoorus ? location.search : "");
    next.set("q", q);
    navigate(`/boorus?${next}`, { state: { back: true } });
  };
  useEffect(() => {
    if (!menu) return;
    const close = () => setMenu(null);
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && setMenu(null);
    const outsideClick = (e: MouseEvent) => {
      if (!menuBox.current?.contains(e.target as Node)) close();
    };
    window.addEventListener("click", outsideClick, true);
    window.addEventListener("contextmenu", outsideClick, true);
    window.addEventListener("blur", close);
    window.addEventListener("resize", close);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("click", outsideClick, true);
      window.removeEventListener("contextmenu", outsideClick, true);
      window.removeEventListener("blur", close);
      window.removeEventListener("resize", close);
      window.removeEventListener("keydown", onKey);
    };
  }, [menu]);
  const terms = current.split(/\s+/).filter(Boolean);
  return (
    <>
      {tags.map((t) => {
        const who = creators.get(tagKey(t));
        return (
        <span
          key={t}
          role="button"
          tabIndex={0}
          className={`booru-tag clickable ns-${tagKind(t) || "none"}${who ? (who.followed ? " followed" : " known") : ""}`}
          title={[
            title?.(t),
            who && (who.followed ? `You follow ${who.name}` : `${who.name} on the mirror sites (not followed)`),
            onTagSearch ? "Click: filter downloaded files · right-click: more" : "Click: search the boorus for it · right-click: more",
          ]
            .filter(Boolean)
            .join("\n")}
          onClick={(e) => {
            e.stopPropagation();
            if (onTagSearch) onTagSearch(t);
            else searchBoorus(tagForSearch(t));
          }}
          onContextMenu={(e) => {
            e.preventDefault();
            e.stopPropagation();
            setMenu({ tag: t, x: e.clientX, y: e.clientY });
          }}
        >
          {who?.followed && <span className="tag-followed">✓ </span>}
          {t}
        </span>
        );
      })}
      {menu &&
        createPortal(
          (() => {
            const term = tagForSearch(menu.tag);
            const has = terms.includes(term);
            const excluded = terms.includes(`-${term}`);
            const without = terms.filter((x) => x !== term && x !== `-${term}`);
            return (
              <div ref={menuBox} className="context-menu" style={{ left: menu.x, top: menu.y }} onClick={(e) => e.stopPropagation()} onContextMenu={(e) => e.preventDefault()}>
                <button onClick={() => (setMenu(null), searchBoorus(term))}>Search the boorus for {term}</button>
                {current && !has && (
                  <button onClick={() => (setMenu(null), searchBoorus([...without, term].join(" ")))}>Add to this search</button>
                )}
                {current && !excluded && (
                  <button onClick={() => (setMenu(null), searchBoorus([...without, `-${term}`].join(" ")))}>Exclude from this search</button>
                )}
                {current && (has || excluded) && without.length > 0 && (
                  <button onClick={() => (setMenu(null), searchBoorus(without.join(" ")))}>Remove from this search</button>
                )}
                <hr />
                {(() => {
                  const who = creators.get(tagKey(menu.tag));
                  return (
                    who && (
                      <button onClick={() => (setMenu(null), navigate(appCreatorPath(who.site, who.service, who.creatorId)))}>
                        Open creator: {who.name}
                        {who.followed ? " ✓" : ""}
                      </button>
                    )
                  );
                })()}
                <button onClick={() => (setMenu(null), navigate(`/browse/all?q=${encodeURIComponent(tagAsName(menu.tag))}`, { state: { back: true } }))}>
                  Search the mirror sites for “{tagAsName(menu.tag)}”
                </button>
                <button
                  onClick={() => {
                    setMenu(null);
                    void navigator.clipboard.writeText(term).then(() => notify("Tag copied"));
                  }}
                >
                  Copy tag
                </button>
              </div>
            );
          })(),
          document.body,
        )}
    </>
  );
}

export function BooruPostTags({ p, open = false, onTagSearch, onTagMenuOpen }: {
  p: BooruPost; open?: boolean; onTagSearch?: (tag: string) => void; onTagMenuOpen?: (open: boolean) => void;
}) {
  const [all, setAll] = useState(open);
  const sorted = sortTags(p.tags);
  const named = sorted.filter((t) => tagKind(t) && !t.startsWith("rating:"));
  const rest = sorted.filter((t) => !tagKind(t) || t.startsWith("rating:"));
  if (p.viaHydrus && p.tags.length === 0) return <span className="muted small">Link from Hydrus</span>;
  return (
    <div className="booru-tags">
      <TagChips tags={all ? sorted : named} onTagSearch={onTagSearch} onTagMenuOpen={onTagMenuOpen} />
      {rest.length > 0 && (
        <button className="link small" onClick={() => setAll(!all)}>
          {all ? "fewer" : `+${rest.length} tags`}
        </button>
      )}
    </div>
  );
}

/** One list of the tags of several booru posts of the same file: a tag that
 * more than one booru has is listed once (the namespaced form wins). */
function mergeTags(posts: BooruPost[], label: (k: string) => string) {
  const by = new Map<string, { tag: string; boorus: string[] }>();
  for (const p of posts) {
    for (const t of p.tags) {
      const key = bare(t);
      const cur = by.get(key);
      if (!cur) by.set(key, { tag: t, boorus: [label(p.booru)] });
      else {
        if (!tagKind(cur.tag) && tagKind(t)) cur.tag = t;
        if (!cur.boorus.includes(label(p.booru))) cur.boorus.push(label(p.booru));
      }
    }
  }
  const tags = sortTags([...by.values()].map((v) => v.tag));
  const from = new Map([...by.values()].map((v) => [v.tag, v.boorus]));
  return { tags, from };
}

/** The tags the boorus have for one file (by its hashes): merged across the
 * boorus by default, or per booru post: for the viewer's details panel. */
export function FileBooruTags({ libraryId, md5, sha256, onTagSearch, onTagMenuOpen }: {
  libraryId?: number | null;
  md5?: string | null;
  sha256?: string | null;
  onTagSearch?: (tag: string) => void;
  onTagMenuOpen?: (open: boolean) => void;
}) {
  const [perBooru, setPerBooru] = useState(false);
  const q = useQuery({
    queryKey: ["fileBooruPosts", libraryId ?? null, md5 ?? null, sha256 ?? null],
    queryFn: () => api.fileBooruPosts(libraryId ?? null, md5 ?? null, sha256 ?? null),
    enabled: libraryId != null || !!md5 || !!sha256,
    staleTime: 60_000,
  });
  const labels = useQuery({ queryKey: ["booruSites"], queryFn: api.booruSites, staleTime: Infinity });
  const label = (k: string) => labels.data?.find((b) => b.key === k)?.label ?? k;
  if (!q.data?.length) return null;
  const many = q.data.length > 1;
  const links = (
    <div className="viewer-booru-links">
      {q.data.map((p) => (
        <button key={`${p.booru}-${p.id}`} className="link small" onClick={() => openUrl(p.url)} title="Open the post on the booru">
          {label(p.booru)} #{p.id} ↗
        </button>
      ))}
    </div>
  );
  const merged = many && !perBooru ? mergeTags(q.data, label) : null;
  return (
    <div className="viewer-booru-tags">
      <div className="row" style={{ justifyContent: "space-between", gap: 8 }}>
        <b className="small">Booru tags</b>
        {many && (
          <button className="link small" onClick={() => setPerBooru(!perBooru)}>
            {perBooru ? "merged" : "per booru"}
          </button>
        )}
      </div>
      {merged ? (
        <div className="viewer-booru-post">
          {links}
          <div className="booru-tags">
            <TagChips tags={merged.tags} title={(t) => merged.from.get(t)?.join(", ")} onTagSearch={onTagSearch} onTagMenuOpen={onTagMenuOpen} />
          </div>
        </div>
      ) : (
        q.data.map((p) => (
          <div key={`${p.booru}-${p.id}`} className="viewer-booru-post">
            <button className="link small" onClick={() => openUrl(p.url)} title="Open the post on the booru">
              {label(p.booru)} #{p.id} ↗
            </button>
            <BooruPostTags p={p} open={!many} onTagSearch={onTagSearch} onTagMenuOpen={onTagMenuOpen} />
          </div>
        ))
      )}
    </div>
  );
}

/** Booru tags as typed: spaces and newlines split them, as on the boorus. */
export function parseTagList(text: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const t of text.split(/[\s,]+/)) {
    const k = t.trim().toLowerCase();
    if (k && !seen.has(k)) {
      seen.add(k);
      out.push(k);
    }
  }
  return out;
}

/**
 * A booru tag blacklist: posts whose file has any of these tags (on any
 * booru that has the file) are never downloaded.
 */
export function BooruTagListEditor({
  tags,
  onSave,
  saving,
  placeholder,
}: {
  tags: string[];
  onSave: (tags: string[]) => void;
  saving?: boolean;
  placeholder?: string;
}) {
  const [text, setText] = useState(tags.join(" "));
  const saved = tags.join(" ");
  const [base, setBase] = useState(saved);
  // Follow the saved list when it changes elsewhere and nothing is typed.
  if (saved !== base) {
    setBase(saved);
    if (parseTagList(text).join(" ") === base) setText(saved);
  }
  const next = parseTagList(text);
  const dirty = next.join(" ") !== saved;
  return (
    <div className="booru-tag-list">
      <textarea
        rows={3}
        spellCheck={false}
        value={text}
        placeholder={placeholder ?? "e.g. scat gore loli (spaces between tags; a namespace like artist:name is optional)"}
        onChange={(e) => setText(e.target.value)}
      />
      <div className="row gap">
        <button className="btn small primary" disabled={!dirty || saving} onClick={() => onSave(next)}>
          Save
        </button>
        {dirty && (
          <button className="btn small ghost" onClick={() => setText(saved)}>
            Undo
          </button>
        )}
        <span className="muted small">
          {next.length} tag{next.length === 1 ? "" : "s"}
        </span>
      </div>
    </div>
  );
}

/** The creator's own booru tag blacklist (on top of the global one). */
export function CreatorBooruTagsPanel({
  service,
  creatorId,
  onClose,
}: {
  service: string;
  creatorId: string;
  onClose: () => void;
}) {
  const qc = useQueryClient();
  const tags = useQuery({
    queryKey: ["creatorBlockedTags", service, creatorId],
    queryFn: () => api.creatorBlockedTags(service, creatorId),
  });
  const save = useMutation({
    mutationFn: (t: string[]) => api.setCreatorBlockedTags(service, creatorId, t),
    onSuccess: () => {
      notify("Booru tag blacklist saved");
      for (const k of ["creatorBlockedTags", "booruCreatorPosts", "creatorBoorus"])
        qc.invalidateQueries({ queryKey: [k, service, creatorId] });
    },
    onError: (e) => notify(String(e), "err"),
  });
  return (
    <section className="card filter-panel">
      <div className="row between gap wrap">
        <h3>Booru tag blacklist</h3>
        <span className="muted small">
          Booru posts whose file has any of these tags (on any booru) aren't downloaded. The list in Settings → Boorus counts
          for every creator too.
        </span>
        <button className="icon-btn" title="Close" onClick={onClose}>
          ✕
        </button>
      </div>
      {tags.data && <BooruTagListEditor tags={tags.data} saving={save.isPending} onSave={(t) => save.mutate(t)} />}
    </section>
  );
}

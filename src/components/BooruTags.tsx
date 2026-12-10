import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type BooruPost } from "../lib/api";

/** A tag's namespace for its colour. */
function tagKind(t: string) {
  const i = t.indexOf(":");
  return i > 0 ? t.slice(0, i) : "";
}

export function BooruPostTags({ p }: { p: BooruPost }) {
  const [all, setAll] = useState(false);
  const named = p.tags.filter((t) => tagKind(t) && !t.startsWith("rating:"));
  const rest = p.tags.filter((t) => !tagKind(t) || t.startsWith("rating:"));
  const shown = all ? [...named, ...rest] : named;
  if (p.viaHydrus && p.tags.length === 0) return <span className="muted small">Link from Hydrus</span>;
  return (
    <div className="booru-tags">
      {shown.map((t) => (
        <span key={t} className={`booru-tag ns-${tagKind(t) || "none"}`}>
          {t}
        </span>
      ))}
      {rest.length > 0 && (
        <button className="link small" onClick={() => setAll(!all)}>
          {all ? "fewer" : `+${rest.length} tags`}
        </button>
      )}
    </div>
  );
}


/** The tags the boorus have for one file (by its hashes), per booru post:
 * for the viewer's details panel. */
export function FileBooruTags({ libraryId, md5, sha256 }: { libraryId?: number | null; md5?: string | null; sha256?: string | null }) {
  const q = useQuery({
    queryKey: ["fileBooruPosts", libraryId ?? null, md5 ?? null, sha256 ?? null],
    queryFn: () => api.fileBooruPosts(libraryId ?? null, md5 ?? null, sha256 ?? null),
    enabled: libraryId != null || !!md5 || !!sha256,
    staleTime: 60_000,
  });
  const labels = useQuery({ queryKey: ["booruSites"], queryFn: api.booruSites, staleTime: Infinity });
  const label = (k: string) => labels.data?.find((b) => b.key === k)?.label ?? k;
  if (!q.data?.length) return null;
  return (
    <div className="viewer-booru-tags">
      <b className="small">Booru tags</b>
      {q.data.map((p) => (
        <div key={`${p.booru}-${p.id}`} className="viewer-booru-post">
          <button className="link small" onClick={() => openUrl(p.url)} title="Open the post on the booru">
            {label(p.booru)} #{p.id} ↗
          </button>
          <BooruPostTags p={p} />
        </div>
      ))}
    </div>
  );
}

import { useEffect, useRef, useState } from "react";
import type { SiteId } from "../lib/api";
import { SITE_LABELS } from "../lib/site";

/**
 * "Rules ▾": what downloads of this creator skip or keep. Opens the file
 * rules (by name, with the built-in preview GIF and RedGifs skips), the
 * versions rule and the tag rules, each as its own panel.
 */
export function SkipMenu({
  builtIn,
  filter,
  filterOpen,
  onFilter,
  versions,
  versionsOpen,
  onVersions,
  tags,
  tagsOpen,
  onTags,
  booruTags,
  booruTagsOpen,
  onBooruTags,
  sites,
  preferred,
  onPreferred,
}: {
  /** How many built-in skips are on (preview GIFs, RedGifs copies). */
  builtIn: number;
  /** The creator's file rules as text, if any are saved. */
  filter: string | null;
  filterOpen: boolean;
  onFilter: () => void;
  /** The creator's versions rule as text ("HD › SD"), if one is saved. */
  versions: string | null;
  versionsOpen: boolean;
  onVersions: () => void;
  /** The creator's tag rules as text, if any are saved. */
  tags: string | null;
  tagsOpen: boolean;
  onTags: () => void;
  /** The creator's own blacklisted booru tags as text, if any. */
  booruTags: string | null;
  booruTagsOpen: boolean;
  onBooruTags: () => void;
  /** The sites the creator is on (in order); the choice shows with two or more. */
  sites: SiteId[];
  preferred: SiteId | null;
  onPreferred: (s: SiteId | null) => void;
}) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => !box.current?.contains(e.target as Node) && setOpen(false);
    const esc = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("mousedown", away);
    document.addEventListener("keydown", esc);
    return () => {
      document.removeEventListener("mousedown", away);
      document.removeEventListener("keydown", esc);
    };
  }, [open]);
  const count = builtIn + (filter ? 1 : 0) + (versions ? 1 : 0) + (tags ? 1 : 0) + (booruTags ? 1 : 0) + (preferred ? 1 : 0);
  return (
    <div className="popover-anchor" ref={box}>
      <button
        className={`btn ghost${count ? " active-filter" : ""}`}
        title={open ? undefined : "What downloads of this creator skip or keep"}
        onClick={() => setOpen((o) => !o)}
      >
        Rules{count ? ` (${count})` : ""} ▾
      </button>
      {open && (
        <div className="popover skip-menu">
          <div className="muted small">When downloading this creator:</div>
          <button
            className={`rule-choice${filterOpen ? " open" : ""}`}
            onClick={() => {
              onFilter();
              setOpen(false);
            }}
            title={filter ? `File rules: ${filter}` : undefined}
          >
            <strong>
              {filterOpen ? "Hide file rules" : "File rules"}
              {filter ? " ✓" : ""}
            </strong>
            <span className="muted small">
              {filter
                ? filter
                : "Skip or keep files by a word in their name (Black, Alt, 1080…), plus preview GIFs and RedGifs copies"}
              {builtIn ? ` · ${builtIn} built-in skip${builtIn === 1 ? "" : "s"} on` : ""}
            </span>
          </button>
          <button
            className={`rule-choice${versionsOpen ? " open" : ""}`}
            onClick={() => {
              onVersions();
              setOpen(false);
            }}
          >
            <strong>
              {versionsOpen ? "Hide lower versions" : "Lower versions of a post"}
              {versions ? " ✓" : ""}
            </strong>
            <span className="muted small">
              {versions ?? "Posts made several times (per tier, HD/SD): download only the best"}
            </span>
          </button>
          {sites.length > 1 && (
            <label
              className="rule-choice"
              title="When several sites have a post, its files come from this site first (one site may keep smaller, recompressed copies). Merged posts show and download that site's copy of a file."
            >
              <strong>Files from</strong>
              <select value={preferred ?? ""} onChange={(e) => onPreferred((e.target.value || null) as SiteId | null)}>
                <option value="">The sites' order (Settings)</option>
                {sites.map((s) => (
                  <option key={s} value={s}>
                    {SITE_LABELS[s]} first
                  </option>
                ))}
              </select>
            </label>
          )}
          <button
            className={`rule-choice${tagsOpen ? " open" : ""}`}
            onClick={() => {
              onTags();
              setOpen(false);
            }}
          >
            <strong>
              {tagsOpen ? "Hide tag rules" : "Tag rules"}
              {tags ? " ✓" : ""}
            </strong>
            <span className="muted small">
              {tags ?? "Tag posts and files by a word in their title, file names, description or tags (characters, series)"}
            </span>
          </button>
          <button
            className={`rule-choice${booruTagsOpen ? " open" : ""}`}
            onClick={() => {
              onBooruTags();
              setOpen(false);
            }}
          >
            <strong>
              {booruTagsOpen ? "Hide booru tag blacklist" : "Booru tag blacklist"}
              {booruTags ? " ✓" : ""}
            </strong>
            <span className="muted small">
              {booruTags ?? "Don't download booru posts with these tags (on top of the list in Settings → Boorus)"}
            </span>
          </button>
        </div>
      )}
    </div>
  );
}

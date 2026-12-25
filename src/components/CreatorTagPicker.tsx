import { useEffect, useId, useRef, useState } from "react";
import type { TagCount } from "../lib/api";

const allTags = { tag: "", label: "All tags", count: 0 };
const normalize = (text: string) => text.normalize("NFKD").replace(/\p{M}/gu, "").toLocaleLowerCase().replace(/[_-]+/g, " ").trim();

/** Prefer exact/prefix matches, then beginnings of words, then substrings.
 * Preserve the site's most-used-first order within a rank. */
function matchRank(t: TagCount, query: string): number {
  const words = query.split(/\s+/);
  return Math.min(...[t.label, t.tag].map(normalize).map((text) => {
    if (text === query) return 0;
    if (text.startsWith(query)) return 1;
    if (words.every((w) => text.split(/\s+/).some((part) => part.startsWith(w)))) return 2;
    return words.every((w) => text.includes(w)) ? 3 : Infinity;
  }));
}

export function CreatorTagPicker({ tags, value, onChange }: {
  tags: TagCount[];
  value: string;
  onChange: (tag: string) => void;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [index, setIndex] = useState(0);
  const box = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const listId = useId();
  const fallback = value && !tags.some((tag) => tag.tag === value) ? [{ tag: value, label: value, count: 0 }] : [];
  const options = [allTags, ...fallback, ...tags];
  const selected = options.find((t) => t.tag === value) ?? allTags;
  const needle = normalize(query);
  const results = needle ? options.map((t) => ({ t, rank: matchRank(t, needle) }))
    .filter(({ rank }) => Number.isFinite(rank)).sort((a, b) => a.rank - b.rank).map(({ t }) => t) : options;
  const active = Math.min(index, results.length - 1);
  const optionId = (n: number) => `${listId}-${n}`;
  const label = (t: TagCount) => t.tag && t.count > 0 ? `${t.label} (${t.count})` : t.label;
  const close = (focus = false) => {
    setOpen(false);
    if (focus) button.current?.focus();
  };
  const show = () => {
    setQuery("");
    setIndex(Math.max(0, options.findIndex((t) => t.tag === value)));
    setOpen(true);
  };
  const select = (t: TagCount) => {
    onChange(t.tag);
    close(true);
  };
  useEffect(() => {
    if (!open) return;
    input.current?.focus();
    const outside = (e: PointerEvent) => {
      if (e.target instanceof Node && !box.current?.contains(e.target)) setOpen(false);
    };
    document.addEventListener("pointerdown", outside, true);
    return () => document.removeEventListener("pointerdown", outside, true);
  }, [open]);
  useEffect(() => {
    if (open && active >= 0) document.getElementById(optionId(active))?.scrollIntoView({ block: "nearest" });
  }, [open, active, listId, needle]);
  return (
    <div className="popover-anchor creator-tag-picker" ref={box}>
      <button type="button" ref={button} className={`btn creator-tag-trigger ${value ? "active-filter" : ""}`}
        aria-label={`Creator tag: ${label(selected)}`} aria-expanded={open} aria-haspopup="listbox"
        title="Only posts with this tag (the creator's own tags)"
        onClick={() => open ? close() : show()}
        onKeyDown={(e) => { if (e.key === "ArrowDown" && !open) { e.preventDefault(); show(); } }}>
        <span className="ellipsis">{label(selected)}</span><span aria-hidden="true" className="muted">▾</span>
      </button>
      {open && (
        <div className="popover creator-tag-popover">
          <input ref={input} type="text" role="combobox" aria-label="Search creator tags" aria-autocomplete="list"
            aria-expanded="true" aria-controls={listId} aria-activedescendant={active >= 0 ? optionId(active) : undefined}
            placeholder="Search tags…" value={query} onChange={(e) => { setQuery(e.target.value); setIndex(0); }}
            onKeyDown={(e) => {
              switch (e.key) {
                case "ArrowDown": e.preventDefault(); setIndex(Math.min(active + 1, Math.max(0, results.length - 1))); break;
                case "ArrowUp": e.preventDefault(); setIndex(Math.max(0, active - 1)); break;
                case "Enter": e.preventDefault(); if (active >= 0 && !e.nativeEvent.isComposing) select(results[active]); break;
                case "Escape": e.preventDefault(); e.stopPropagation(); close(true); break;
                case "Tab": close(); break;
              }
            }} />
          <div id={listId} role="listbox" aria-label="Creator tags" className="creator-tag-options">
            {results.map((t, i) => (
              <div key={t.tag} id={optionId(i)} role="option" aria-selected={i === active}
                className={`creator-tag-option${i === active ? " highlighted" : ""}`}
                onMouseMove={() => setIndex(i)} onMouseDown={(e) => e.preventDefault()} onClick={() => select(t)}>
                <span>{t.label}{t.count > 0 && <> ({t.count})</>}</span>
                {t.tag === value && <span className="ok" aria-hidden="true">✓</span>}
              </div>
            ))}
            {!results.length && <p className="muted small" role="status">No matching tags.</p>}
          </div>
        </div>
      )}
    </div>
  );
}

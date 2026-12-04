import { useEffect, useRef, useState } from "react";
import type { LibraryCreator } from "../lib/api";

export type Pick = "in" | "out";

/** "site:service:id", how creators are named in library filters. */
export const creatorKey = (c: LibraryCreator["creator"]) => `${c.site}:${c.service}:${c.id}`;

/**
 * "Creators ▾": a searchable list of creators with three-state boxes. A click
 * cycles a creator through shown only (✓), hidden (✕) and no filter. With
 * any ✓, only those creators are shown; ✕ always hides.
 */
export function CreatorPicker({
  creators,
  picks,
  onChange,
}: {
  creators: LibraryCreator[];
  picks: Record<string, Pick>;
  onChange: (p: Record<string, Pick>) => void;
}) {
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState("");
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
  const name = (lc: LibraryCreator) => lc.creator.displayName || lc.creator.name || lc.creator.id;
  const shown = creators
    .filter((lc) => !q || name(lc).toLowerCase().includes(q.toLowerCase()))
    .sort((a, b) => {
      // Picked first, then by name.
      const pa = picks[creatorKey(a.creator)] ? 0 : 1;
      const pb = picks[creatorKey(b.creator)] ? 0 : 1;
      return pa - pb || name(a).localeCompare(name(b));
    });
  const cycle = (k: string) => {
    const next = { ...picks };
    const cur = picks[k];
    if (!cur) next[k] = "in";
    else if (cur === "in") next[k] = "out";
    else delete next[k];
    onChange(next);
  };
  const ins = Object.values(picks).filter((v) => v === "in").length;
  const outs = Object.values(picks).filter((v) => v === "out").length;
  const label = ins || outs ? `Creators (${[ins && `${ins} shown`, outs && `${outs} hidden`].filter(Boolean).join(", ")})` : "All creators";
  return (
    <div className="popover-anchor" ref={box}>
      <button className={`btn${ins || outs ? " active-filter" : ""}`} onClick={() => setOpen((o) => !o)}>
        {label} ▾
      </button>
      {open && (
        <div className="popover creator-picker" style={{ left: 0, right: "auto" }}>
          <input autoFocus placeholder="Find a creator…" value={q} onChange={(e) => setQ(e.target.value)} />
          <div className="muted small">Click: ✓ only these · again: ✕ hide · again: clear</div>
          <div className="creator-picker-list">
            {shown.map((lc) => {
              const k = creatorKey(lc.creator);
              const p = picks[k];
              return (
                <button key={k} className={`tri-row${p ? ` ${p}` : ""}`} onClick={() => cycle(k)} title={`${lc.creator.site} · ${lc.creator.service}`}>
                  <span className="tri-box">{p === "in" ? "✓" : p === "out" ? "✕" : ""}</span>
                  <span className="ellipsis">{name(lc)}</span>
                  <span className="muted small">
                    {lc.creator.site} · {lc.posts}
                  </span>
                </button>
              );
            })}
            {shown.length === 0 && <div className="muted small">No creators match.</div>}
          </div>
          {(ins > 0 || outs > 0) && (
            <button className="btn small" onClick={() => onChange({})}>
              Clear
            </button>
          )}
        </div>
      )}
    </div>
  );
}

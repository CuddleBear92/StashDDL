import { useEffect, useRef, useState } from "react";

export interface SkipOption {
  label: string;
  hint: string;
  checked: boolean;
  onChange: (v: boolean) => void;
}

/**
 * "Skip ▾": what downloads of this creator leave out, as checkboxes in one
 * dropdown, plus the file-name filter (opened as its own panel).
 */
export function SkipMenu({
  options,
  filter,
  filterOpen,
  onFilter,
  versions,
  versionsOpen,
  onVersions,
}: {
  options: SkipOption[];
  /** The creator's file filter pattern, if one is saved. */
  filter: string | null;
  filterOpen: boolean;
  onFilter: () => void;
  /** The creator's versions rule as text ("HD › SD"), if one is saved. */
  versions: string | null;
  versionsOpen: boolean;
  onVersions: () => void;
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
  const count = options.filter((o) => o.checked).length + (filter ? 1 : 0) + (versions ? 1 : 0);
  return (
    <div className="popover-anchor" ref={box}>
      <button
        className={`btn ghost${count ? " active-filter" : ""}`}
        title={open ? undefined : "Files to leave out when downloading this creator"}
        onClick={() => setOpen((o) => !o)}
      >
        Skip{count ? ` (${count})` : ""} ▾
      </button>
      {open && (
        <div className="popover skip-menu">
          <div className="muted small">When downloading this creator, skip:</div>
          {options.map((o) => (
            <label key={o.label} className="check skip-option" title={o.hint}>
              <input type="checkbox" checked={o.checked} onChange={(e) => o.onChange(e.target.checked)} />
              <span>
                {o.label}
                <span className="muted small block">{o.hint}</span>
              </span>
            </label>
          ))}
          <hr />
          <button
            className="btn small"
            onClick={() => {
              onFilter();
              setOpen(false);
            }}
            title={filter ? `File filter: ${filter}` : undefined}
          >
            {filterOpen ? "Hide file filter" : filter ? "Edit file filter ✓" : "File filter (by name)…"}
          </button>
          <button
            className="btn small"
            onClick={() => {
              onVersions();
              setOpen(false);
            }}
            title={versions ? `Versions: ${versions}` : "Posts the creator makes several times (per tier or quality): download only the best"}
          >
            {versionsOpen ? "Hide versions" : versions ? `Lower versions ✓ (${versions})` : "Lower versions of a post (tiers, HD/SD)…"}
          </button>
        </div>
      )}
    </div>
  );
}

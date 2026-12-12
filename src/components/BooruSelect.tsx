import { useEffect, useRef, useState } from "react";

type Opt = { key: string; label: string };

/**
 * Which booru to search: a dropdown where the booru.org boards are one
 * entry that opens a list of its own to the right (there can be many).
 */
export function BooruSelect({
  value,
  onChange,
  sites,
  allLabel,
}: {
  value: string;
  onChange: (key: string) => void;
  sites: Opt[];
  allLabel: string;
}) {
  const [open, setOpen] = useState(false);
  const [sub, setSub] = useState(false);
  const [filter, setFilter] = useState("");
  const root = useRef<HTMLDivElement>(null);
  const boards = sites.filter((s) => s.key.startsWith("borg-"));
  const others = sites.filter((s) => !s.key.startsWith("borg-"));
  const current = sites.find((s) => s.key === value);

  useEffect(() => {
    if (!open) return;
    const away = (e: MouseEvent) => !root.current?.contains(e.target as Node) && setOpen(false);
    const key = (e: KeyboardEvent) => e.key === "Escape" && setOpen(false);
    document.addEventListener("mousedown", away);
    document.addEventListener("keydown", key);
    return () => {
      document.removeEventListener("mousedown", away);
      document.removeEventListener("keydown", key);
    };
  }, [open]);
  useEffect(() => {
    if (!open) {
      setSub(false);
      setFilter("");
    }
  }, [open]);

  const pick = (k: string) => {
    onChange(k);
    setOpen(false);
  };
  const f = filter.trim().toLowerCase();
  const shownBoards = f ? boards.filter((b) => b.label.toLowerCase().includes(f) || b.key.includes(f)) : boards;

  return (
    <div className="booru-select" ref={root}>
      <button type="button" className="booru-select-btn" title="Which booru to search" onClick={() => setOpen((o) => !o)}>
        <span>{current ? (current.key.startsWith("borg-") ? `booru.org: ${current.label}` : current.label) : allLabel}</span>
        <span className="muted">▾</span>
      </button>
      {open && (
        <div className="booru-select-menu context-menu">
          <div className="booru-select-list">
          <button type="button" className={!value ? "on" : ""} onMouseEnter={() => setSub(false)} onClick={() => pick("")}>
            {allLabel}
          </button>
          {others.map((s) => (
            <button
              type="button"
              key={s.key}
              className={s.key === value ? "on" : ""}
              onMouseEnter={() => setSub(false)}
              onClick={() => pick(s.key)}
            >
              {s.label}
            </button>
          ))}
          </div>
          {boards.length > 0 && (
            <div className="booru-select-group" onMouseEnter={() => setSub(true)}>
              <button type="button" className={`booru-select-parent${current?.key.startsWith("borg-") ? " on" : ""}`} onClick={() => setSub((v) => !v)}>
                <span>booru.org ({boards.length})</span>
                <span className="muted">▸</span>
              </button>
              {sub && (
                <div className="booru-select-sub context-menu">
                  {boards.length > 8 && (
                    <input
                      autoFocus
                      placeholder="Filter boards…"
                      value={filter}
                      onChange={(e) => setFilter(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          e.preventDefault();
                          if (shownBoards[0]) pick(shownBoards[0].key);
                        }
                      }}
                    />
                  )}
                  <div className="booru-select-scroll">
                    {shownBoards.map((s) => (
                      <button type="button" key={s.key} className={s.key === value ? "on" : ""} onClick={() => pick(s.key)}>
                        {s.label}
                      </button>
                    ))}
                    {shownBoards.length === 0 && <span className="muted small" style={{ padding: "6px 10px" }}>No board matches</span>}
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

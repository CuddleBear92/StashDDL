import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { booruIcon } from "../lib/favicons";
import { useDismissiblePopover } from "../lib/useDismissiblePopover";

type Opt = { key: string; label: string };

function BoardLabel({ board, label, group }: { board?: string; label: string; group?: boolean }) {
  // Static marks only: opening a filter should not contact any board.
  const icon = board ? booruIcon(board) : undefined;
  const fallback = group || board?.startsWith("borg-") ? "B" : board ? label.charAt(0).toUpperCase() : "•";
  return (
    <span className="booru-select-label">
      {icon
        ? <img className="booru-select-icon" src={icon} alt="" />
        : <span className="booru-select-icon muted" aria-hidden="true">{fallback}</span>}
      <span className="booru-select-name">{label}</span>
    </span>
  );
}

/**
 * Which booru to search: a dropdown where the booru.org boards are one
 * entry that opens a list of its own to the right (there can be many).
 */
export function BooruSelect({
  value,
  onChange,
  sites,
  allLabel,
  groupBoards = true,
}: {
  value: string;
  onChange: (key: string) => void;
  sites: Opt[];
  allLabel: string;
  groupBoards?: boolean;
}) {
  const { open, setOpen, box: root } = useDismissiblePopover();
  const [sub, setSub] = useState(false);
  const [filter, setFilter] = useState("");
  const trigger = useRef<HTMLButtonElement>(null);
  const initialFocus = useRef<"first" | "last" | null>(null);
  const popupId = useId();
  const isGrouped = (s: Opt) => groupBoards && s.key.startsWith("borg-");
  const boards = sites.filter(isGrouped);
  const others = sites.filter((s) => !isGrouped(s));
  const optionButtons = () => Array.from(root.current?.querySelectorAll<HTMLButtonElement>(".booru-select-menu button") ?? []);

  useLayoutEffect(() => {
    const target = initialFocus.current;
    if (!open || !target) return;
    initialFocus.current = null;
    const buttons = root.current?.querySelectorAll<HTMLButtonElement>(".booru-select-menu button");
    if (buttons?.length) buttons[target === "last" ? buttons.length - 1 : 0].focus();
  }, [open, root]);
  const current = sites.find((s) => s.key === value);

  useEffect(() => {
    if (!open) {
      setSub(false);
      setFilter("");
    }
  }, [open]);

  const pick = (k: string) => {
    trigger.current?.focus();
    onChange(k);
    setOpen(false);
  };
  const f = filter.trim().toLowerCase();
  const shownBoards = f ? boards.filter((b) => b.label.toLowerCase().includes(f) || b.key.includes(f)) : boards;

  return (
    <div className="booru-select" ref={root}
      onBlur={(e) => { if (e.relatedTarget && !e.currentTarget.contains(e.relatedTarget)) setOpen(false); }}
      onKeyDown={(e) => {
        if (open && e.key === "Escape") {
          e.stopPropagation();
          trigger.current?.focus();
          setOpen(false);
          return;
        }
        if (e.target instanceof HTMLInputElement) return;
        if (open && e.key.length === 1 && e.key.trim() && !e.ctrlKey && !e.metaKey && !e.altKey) {
          const buttons = optionButtons();
          const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
          const next = buttons.slice(at + 1).concat(buttons.slice(0, at + 1)).find((button) =>
            button.querySelector(".booru-select-name")?.textContent?.toLowerCase().startsWith(e.key.toLowerCase()),
          );
          if (next) {
            e.preventDefault();
            next.focus();
          }
          return;
        }
        if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(e.key)) return;
        if (!open && e.key !== "ArrowUp" && e.key !== "ArrowDown") return;
        e.preventDefault();
        if (!open) {
          initialFocus.current = e.key === "ArrowUp" ? "last" : "first";
          setOpen(true);
          return;
        }
        const buttons = optionButtons();
        const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
        const last = buttons.length - 1;
        const next = e.key === "Home" ? 0 : e.key === "End" ? last
          : e.key === "ArrowDown" ? Math.min(at + 1, last) : at < 0 ? last : Math.max(at - 1, 0);
        buttons[next]?.focus();
      }}
    >
      <button ref={trigger} type="button" className="booru-select-btn" title="Which booru to show"
        aria-expanded={open} aria-controls={open ? popupId : undefined} onClick={() => setOpen((o) => !o)}>
        <BoardLabel board={current?.key} label={current ? (isGrouped(current) ? `booru.org: ${current.label}` : current.label) : allLabel} />
        <span className="muted">▾</span>
      </button>
      {open && (
        <div id={popupId} className="booru-select-menu context-menu">
          <div className="booru-select-list">
          <button type="button" className={!value ? "on" : ""} aria-pressed={!value} onMouseEnter={() => setSub(false)} onClick={() => pick("")}>
            <BoardLabel label={allLabel} />
          </button>
          {others.map((s) => (
            <button
              type="button"
              key={s.key}
              className={s.key === value ? "on" : ""} aria-pressed={s.key === value}
              onMouseEnter={() => setSub(false)}
              onClick={() => pick(s.key)}
            >
              <BoardLabel board={s.key} label={s.label} />
            </button>
          ))}
          </div>
          {boards.length > 0 && (
            <div className="booru-select-group" onMouseEnter={() => setSub(true)}>
              <button type="button" className={`booru-select-parent${current?.key.startsWith("borg-") ? " on" : ""}`} aria-expanded={sub} onClick={() => setSub(true)}>
                <BoardLabel label={`booru.org (${boards.length})`} group />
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
                      <button type="button" key={s.key} className={s.key === value ? "on" : ""} aria-pressed={s.key === value} onClick={() => pick(s.key)}>
                        <BoardLabel board={s.key} label={s.label} />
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

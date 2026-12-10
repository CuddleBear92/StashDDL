import { useEffect, useMemo, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { api } from "../lib/api";
import { formatBytes } from "../lib/media";
import { notify } from "./Toasts";

type Level = "ERROR" | "WARN" | "INFO" | "DEBUG" | "TRACE";
const LEVELS: Level[] = ["ERROR", "WARN", "INFO", "DEBUG", "TRACE"];
/** Most lines drawn at once; the newest are kept. */
const MAX_LINES = 4000;

interface Line {
  n: number;
  time: string;
  level: Level | null;
  target: string;
  msg: string;
}

/** `[2026-12-10T10:00:00Z INFO  stashddl_lib::db] text` */
const HEAD = /^\[(\S+) (ERROR|WARN|INFO|DEBUG|TRACE)\s+([^\]]*)\] ?(.*)$/;

function parse(text: string): Line[] {
  const out: Line[] = [];
  let last: Level | null = null;
  text.split("\n").forEach((raw, i) => {
    if (!raw && i > 0) return;
    const m = HEAD.exec(raw);
    if (m) {
      last = m[2] as Level;
      out.push({ n: i + 1, time: m[1].replace("T", " ").replace(/Z$/, ""), level: last, target: m[3], msg: m[4] });
    } else {
      // A message over several lines keeps its first line's level.
      out.push({ n: i + 1, time: "", level: last, target: "", msg: raw });
    }
  });
  return out;
}

/** Today's log, with errors and warnings marked. Opened from Settings. */
export function LogOverlay({ onClose }: { onClose: () => void }) {
  const q = useQuery({ queryKey: ["log-text"], queryFn: () => api.logText(false), staleTime: 0, gcTime: 0 });
  const [show, setShow] = useState<Record<Level, boolean>>({ ERROR: true, WARN: true, INFO: true, DEBUG: true, TRACE: true });
  const [find, setFind] = useState("");
  const listRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const key = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [onClose]);

  const lines = useMemo(() => parse(q.data?.text ?? ""), [q.data]);
  const counts = useMemo(() => {
    const c: Record<string, number> = {};
    for (const l of lines) if (l.level && l.time) c[l.level] = (c[l.level] ?? 0) + 1;
    return c;
  }, [lines]);
  const needle = find.trim().toLowerCase();
  const shown = useMemo(() => {
    const f = lines.filter(
      (l) =>
        (!l.level || show[l.level]) &&
        (!needle || l.msg.toLowerCase().includes(needle) || l.target.toLowerCase().includes(needle)),
    );
    return f.slice(-MAX_LINES);
  }, [lines, show, needle]);
  const hidden = lines.length - shown.length;

  // Start at the newest lines.
  useEffect(() => {
    const el = listRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [shown]);

  const copy = async () => {
    try {
      const all = await api.logText(true);
      await navigator.clipboard.writeText(all.text);
      notify(`Copied the whole log (${formatBytes(all.size)})`);
    } catch (e) {
      notify(`Could not copy the log: ${String(e)}`);
    }
  };

  return (
    <div className="dialog-backdrop" onClick={onClose}>
      <div className="dialog log-view" onClick={(e) => e.stopPropagation()}>
        <div className="dialog-head">
          <h3>Log</h3>
          <button className="icon-btn" title="Close (Esc)" onClick={onClose}>
            ✕
          </button>
        </div>
        <div className="row gap wrap small">
          {LEVELS.map((lv) => (
            <button
              key={lv}
              className={`log-level-toggle lv-${lv.toLowerCase()}${show[lv] ? " on" : ""}`}
              onClick={() => setShow((s) => ({ ...s, [lv]: !s[lv] }))}
              title={show[lv] ? `Hide ${lv.toLowerCase()} lines` : `Show ${lv.toLowerCase()} lines`}
            >
              {lv.toLowerCase()} {counts[lv] ?? 0}
            </button>
          ))}
          <input className="grow" placeholder="Find in the log…" value={find} onChange={(e) => setFind(e.target.value)} />
          <button className="btn" onClick={() => void q.refetch()} disabled={q.isFetching} title="Read the log again">
            Refresh
          </button>
          <button className="btn" onClick={() => void copy()} title="Copy the whole of today's log, to paste into a report">
            Copy all
          </button>
          <button className="btn" onClick={() => void api.openLogFolder()} title="Open the folder with every day's log (older days are zipped)">
            Folder
          </button>
        </div>
        <div className="log-lines" ref={listRef}>
          {q.isLoading && <div className="muted small">Reading the log…</div>}
          {q.isError && <div className="err small">{String(q.error)}</div>}
          {q.data && !lines.length && <div className="muted small">Nothing logged yet today.</div>}
          {shown.map((l) => (
            <div key={l.n} className={`log-line${l.level ? ` lv-${l.level.toLowerCase()}` : ""}${l.time ? "" : " more"}`}>
              {l.time && <span className="log-time">{l.time}</span>}
              {l.time && <span className="log-level">{l.level}</span>}
              {l.target && <span className="log-target">{l.target.replace(/^stashddl_lib::/, "")}</span>}
              <span className="log-msg">{l.msg}</span>
            </div>
          ))}
        </div>
        {q.data && (
          <div className="muted small log-foot" title={q.data.path}>
            {q.data.path} · {formatBytes(q.data.size)}
            {q.data.cut > 0 && ` · showing the last ${formatBytes(q.data.size - q.data.cut)}`}
            {hidden > 0 && ` · ${hidden} lines hidden`}
          </div>
        )}
      </div>
    </div>
  );
}
